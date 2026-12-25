"""macOS: python3 crates/kernel/bench/measure.py [--runs 3]

Run optimized builds on the same display. Leave the windows visible. CPU is
percent of one core. Energy is the process counter, not wall power. Frame and
input samples are application callbacks, not physical display presentations.
The window does not take the keyboard, so work can go on in other apps.
"""
import argparse
import ctypes as c
import json
import math
import os
from pathlib import Path
import plistlib
import queue
import statistics
import subprocess
import threading
import time

TARGET = Path(os.environ.get('CARGO_TARGET_DIR', Path(__file__).resolve().parents[3] / 'target'))
STAGES = ('scroll', 'stream', 'typing', 'idle')
SYSTEM = c.CDLL('/usr/lib/libSystem.B.dylib', use_errno=True)
TIMEBASE = (c.c_uint32 * 2)()
SYSTEM.mach_timebase_info(TIMEBASE)
NS_PER_TICK = TIMEBASE[0] / TIMEBASE[1]


def metal_ns(roles):
    # Apple Silicon: the AGX driver reports accumulated per-client Metal
    # work, not GPU utilization across the whole system or WindowServer.
    data = subprocess.check_output(['/usr/sbin/ioreg', '-ar', '-c', 'AGXDeviceUserClient'])
    if not data:
        return None
    times = []
    for client in plistlib.loads(data):
        creator = client.get('IOUserClientCreator', '').split(',')[0]
        if not creator.startswith('pid ') or creator[4:] not in {str(pid) for pid in roles}:
            continue
        for stat in client.get('AppUsage', []):
            if stat.get('API') == 'Metal' and 'accumulatedGPUTime' in stat:
                times.append(stat['accumulatedGPUTime'])
    return sum(times) if times else None


def usage(pid):
    # sys/resource.h rusage_info_v6, UUID (16 bytes) then uint64_t counters.
    buf = (c.c_uint64 * 64)()
    if SYSTEM.proc_pid_rusage(pid, 6, buf):
        raise OSError(c.get_errno(), f'Cannot sample PID {pid}')
    return dict(cpu_ns=(buf[2] + buf[3]) * NS_PER_TICK, footprint=buf[9],
                energy_nj=buf[42])


def summarize(samples):
    def percentile(values, fraction):
        return sorted(values)[math.ceil(len(values) * fraction) - 1]

    out = {'startup_ms': samples['startup_ms'], 'replay_ms': samples['replay_ms']}
    for stage in ('scroll','stream','typing','input'):
        values = samples[stage]
        if not values:
            raise RuntimeError('No samples: ' + stage)
        out[stage + '.n'] = len(values)
        for p in (50, 99):
            out[f'{stage}.p{p}_ms'] = percentile(values, p / 100)

    rows = samples['resources']
    sizes = [sum(r['footprint'] for r in row['processes'].values()) / 2**20 for row in rows]
    out['peak_MiB'] = max(sizes)
    out['growth_MiB'] = sizes[-1] - sizes[0]
    out['end_MiB'] = sizes[-1]
    def counters(start, end, prefix):
        def total(i, field):
            if field == 'metal_ns':
                return rows[i][field]
            return sum(r[field] for r in rows[i]['processes'].values())

        elapsed = rows[end]['seconds'] - rows[start]['seconds']
        cpu = (total(end, 'cpu_ns') - total(start, 'cpu_ns')) / 1e9
        if prefix:
            out[prefix + 'CPU%'] = 100 * cpu / elapsed
        else:
            out['CPU_s'] = cpu
        for field, label, scale in [('energy_nj', 'J', 1e-9), ('metal_ns', 'Metal_ms', 1e-6)]:
            first, last = total(start, field), total(end, field)
            if first is not None and last and last >= first:
                out[prefix + label] = (last - first) * scale

    counters(0, len(rows) - 1, '')
    # Align phases to application callbacks rather than assuming exact durations.
    start = 0
    boundary = 0
    for stage in STAGES:
        boundary += sum(samples[stage]) / 1000
        end = min(range(len(rows)), key=lambda i: abs(rows[i]['seconds'] - boundary))
        if end <= start:
            raise RuntimeError('No process samples: ' + stage)
        out[stage + '.MiB'] = statistics.mean(sizes[start:end + 1])
        counters(start, end, stage + '.')
        start = end
    return out


def run(command):
    seconds = 68 if '--soak' in command else 12
    lines = queue.Queue()
    started = time.monotonic()
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as child:
        def reader():
            for line in child.stdout:
                lines.put(line)
            lines.put(None)

        threading.Thread(target=reader, daemon=True).start()
        roles = {child.pid: 'host'}
        rows = []
        ready = None
        try:
            while time.monotonic() - started < seconds + 25:
                try:
                    line = lines.get(timeout=0.1)
                except queue.Empty:
                    line = ''
                if line is None:
                    raise RuntimeError('Exited before BENCH')
                if line.startswith('BENCH '):
                    result = json.loads(line[6:])
                    if 'error' in result:
                        raise RuntimeError(result['error'])
                    break
                if line.strip() == 'READY':
                    ready = time.monotonic()
                if ready is not None and child.poll() is None:
                    try:
                        measurements = {pid: usage(pid) for pid in roles}
                    except OSError:
                        # The process may exit between poll() and the last sample.
                        if time.monotonic() - ready < seconds - 0.2:
                            raise
                        continue
                    rows.append(dict(seconds=time.monotonic() - ready, processes=measurements,
                                     metal_ns=metal_ns(roles)))
            else:
                raise TimeoutError('Benchmark timeout')
            if ready is None or child.wait(timeout=5):
                raise RuntimeError('Missing READY or nonzero exit')
        finally:
            if child.poll() is None:
                child.kill()
    result.update(processes=roles, resources=rows, startup_ms=(ready - started) * 1000)
    result['summary'] = summarize(result)
    return result


def waits(command, rounds):
    """Block: work and layout until an action is drawn. After: the longest gap
    between the frames that follow. Stretches: every frame for a few seconds."""
    actions, stretches, results = {}, {}, {}
    for i in range(rounds):
        print(f'GPUI {i + 1}/{rounds}', flush=True)
        text = subprocess.check_output(command, text=True, timeout=300)
        report = json.loads(text.split('WAITS ', 1)[1])
        for into, part in [(actions, 'actions'), (stretches, 'stretches'), (results, 'results')]:
            for name, samples in report[part].items():
                into.setdefault(name, []).extend(samples)
    print(f'{"ms":<38}{"n":>5}{"block p50":>11}{"worst":>8}{"after":>8}')
    for name, samples in actions.items():
        block = [s['handle'] + s['draw'] for s in samples]
        after = max(s['after'] for s in samples)
        print(f'{name:<38}{len(block):>5}{statistics.median(block):>11.1f}{max(block):>8.1f}{after:>8.1f}')
    print(f'{"":<38}{"n":>5}{"p50":>11}{"worst":>8}')
    for name, samples in results.items():
        print(f'{name:<38}{len(samples):>5}{statistics.median(samples):>11.1f}{max(samples):>8.1f}')
    print(f'{"":<38}{"n":>5}{"frame p50":>11}{"p99":>8}{"worst":>8}{"CPU%":>8}')
    for name, samples in stretches.items():
        frames = sorted(f for s in samples for f in s['frames'])
        cpu = 100 * sum(s['cpu'] for s in samples) / sum(s['seconds'] for s in samples)
        p99 = frames[math.ceil(len(frames) * 0.99) - 1]
        print(f'{name:<38}{len(frames):>5}{statistics.median(frames):>11.2f}{p99:>8.2f}{frames[-1]:>8.2f}{cpu:>8.0f}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runs', type=int, default=3)
    parser.add_argument('--soak', action='store_true', help='Stream fifteen consecutive 4 s turns')
    parser.add_argument('--long', action='store_true', help='Use a conversation of 10,000 turns')
    parser.add_argument('--waits', action='store_true',
                        help='Time opening, switching, the palette, find, the sidebar and Changes')
    args = parser.parse_args()
    if args.runs < 1:
        parser.error('Need at least one run')
    command = [TARGET / 'release/kernel', '--bench']
    if args.waits:
        return waits(command + ['--waits'], args.runs)
    if args.soak:
        command.append('--soak')
    if args.long:
        command.append('--replay')
    output = TARGET / ('soak.json' if args.soak else 'metrics.json')
    runs = []
    for i in range(args.runs):
        print(f'GPUI {i + 1}/{args.runs}', flush=True)
        runs.append(run(command))
        output.write_text(json.dumps({'GPUI': runs}, indent=2))
    print('Median per-run metrics. Startup includes 1 s settle. Unavailable counters: —')
    for key in dict.fromkeys(k for sample in runs for k in sample['summary']):
        data = [sample['summary'].get(key) for sample in runs]
        value = '—' if None in data else f'{statistics.median(data):.2f}'
        print(f'{key:<19}{value:>10}')
    print(f'Raw samples: {output}')


if __name__ == '__main__':
    main()
