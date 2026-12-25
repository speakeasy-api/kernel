"""Scale one recorded, text-only Kit turn for both rendering harnesses."""
import json
from pathlib import Path

root = Path(__file__).parent
turn = json.loads((root / 'turn.json').read_text())
turns = [dict(turn, prompt=f"{i + 1}. {turn['prompt']}") for i in range(1000)]
(root / 'replay.json').write_text(json.dumps(turns, ensure_ascii=False))
