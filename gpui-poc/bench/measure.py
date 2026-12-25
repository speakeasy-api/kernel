"""macOS: python3 gpui-poc/bench/measure.py /path/to/kernel-web-bench [--runs 3]

Run optimized builds on the same display. Leave the windows visible. CPU is
percent of one core. Energy is the process counter, not wall power. Frame and
input samples are application callbacks, not physical display presentations.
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

TARGET = Path(__file__).resolve().parents[1] / 'target'
STAGES = ('scroll', 'stream', 'typing', 'idle')
SYSTEM = c.CDLL('/usr/lib/libSystem.B.dylib', use_errno=True)
TIMEBASE = (c.c_uint32 * 2)()
SYSTEM.mach_timebase_info(TIMEBASE)
NS_PER_TICK = TIMEBASE[0] / TIMEBASE[1]


def pids():
    buf = (c.c_int * 65536)()
    count = SYSTEM.proc_listallpids(buf, c.sizeof(buf))
    if not 0 < count < len(buf):
        raise RuntimeError('Cannot enumerate active processes')
    return set(buf[:count])


def coalition(pid):
    # PROC_PIDCOALITIONINFO; the first ID is the resource coalition.
    buf = (c.c_uint64 * 8)()
    if SYSTEM.proc_pidinfo(pid, 20, 0, buf, c.sizeof(buf)) >= 8:
        return buf[0]


def webkit(host, before):
    # XPC helpers are parented by launchd. Restrict to new system WebKit
    # executables in the host coalition, then verify their lifetimes on exit.
    group = coalition(host)
    helpers = {}
    path = c.create_string_buffer(4096)
    for pid in pids() - before:
        if not SYSTEM.proc_pidpath(pid, path, len(path)):
            continue
        if b'/WebKit.framework/' not in path.value:
            continue
        name = os.path.basename(os.fsdecode(path.value))
        if not name.startswith('com.apple.WebKit.'):
            continue
        if group and coalition(pid) != group:
            continue
        role = name.split('.')[3]
        if role in helpers.values():
            raise RuntimeError('Ambiguous WebKit attribution; rerun without other launches')
        helpers[pid] = role
    if 'WebContent' not in helpers.values():
        raise RuntimeError('Cannot identify WebContent; refusing a host-only comparison')
    return helpers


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


def run(command, web):
    seconds = 68 if '--soak' in command else 12
    before = pids() if web else set()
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
                    if web:
                        roles.update(webkit(child.pid, before))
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
    if web:
        # The launching terminal may share the coalition. Exclude any lingering
        # unrelated WebKit work instead of silently counting it as our own.
        deadline = time.monotonic() + 4
        while set(roles).intersection(pids()):
            if time.monotonic() > deadline:
                raise RuntimeError(f'WebKit helpers outlived benchmark: {roles}')
            time.sleep(0.1)
    result.update(processes=roles, resources=rows, startup_ms=(ready - started) * 1000)
    result['summary'] = summarize(result)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('web', type=Path)
    parser.add_argument('--runs', type=int, default=3)
    parser.add_argument('--soak', action='store_true', help='Stream fifteen consecutive 4 s turns')
    args = parser.parse_args()
    if args.runs < 1:
        parser.error('Need at least one pair')
    commands = {'GPUI': [TARGET / 'release/kernel-gpui', '--bench'], 'WebKit': [args.web.resolve()]}
    results = {name: [] for name in commands}
    if args.soak:
        for cmd in commands.values():
            cmd.append('--soak')
    output = TARGET / ('soak.json' if args.soak else 'metrics.json')
    for i in range(args.runs):
        for name in list(commands)[::1 if i % 2 == 0 else -1]:
            print(f'{name} {i + 1}/{args.runs}', flush=True)
            sample = run(commands[name], name == 'WebKit')
            results[name].append(sample)
            output.write_text(json.dumps(results, indent=2))
            print('  ' + ', '.join(sample['processes'].values()), flush=True)
    print('Median per-run metrics. Startup includes 1 s settle. Unavailable counters: —')
    print(f'{"Metric":<19}{"GPUI":>10}{"WebKit":>10}{"Web/GPUI":>11}')
    fields = dict.fromkeys(k for runs in results.values() for sample in runs for k in sample['summary'])
    for key in fields:
        values = []
        for runs in results.values():
            data = [s['summary'].get(key) for s in runs]
            values.append(None if None in data else statistics.median(data))
        a, b = values
        ratio = f'{b / a:.2f}x' if a and a > 0 and b is not None and b >= 0 else '—'
        print(f'{key:<19}' + ''.join(f'{x:10.2f}' if x is not None else '         —' for x in values) + f'{ratio:>11}')
    print(f'Raw samples: {output}')


if __name__ == '__main__':
    main()
