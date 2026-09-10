#!/usr/bin/env python3
"""Refresh offline token prices without dropping new vendors or tier fields.

Usage: python3 scripts/update-pricing-snapshot.py [downloaded-litellm.json]
Official, time-bounded corrections live separately in pricing-corrections.json.
"""
import json
import math
from pathlib import Path
import sys
import time
from urllib.request import urlopen

SOURCE = 'https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json'

def valid_number(value):
    return type(value) in (int, float) and math.isfinite(value) and value >= 0


def snapshot(raw):
    result = {}
    for model, entry in raw.items():
        if not isinstance(entry, dict) or not all(valid_number(entry.get(k)) for k in
                ('input_cost_per_token', 'output_cost_per_token')):
            continue
        result[model] = {k: v for k, v in entry.items()
                         if 'cost' in k and ('token' in k or 'cache' in k)}
    if not result:
        raise ValueError('No valid token prices; preserving existing snapshot')
    result['_tokbar_snapshot_timestamp'] = int(time.time())
    return result


if __name__ == '__main__':
    if len(sys.argv) > 1:
        raw = json.loads(Path(sys.argv[1]).read_text())
    else:
        with urlopen(SOURCE, timeout=30) as response:
            raw = json.load(response)
    data = snapshot(raw)
    target = Path(__file__).resolve().parents[1] / 'src-tauri/data/pricing-snapshot.json'
    temporary = target.with_suffix('.json.tmp')
    temporary.write_text(json.dumps(data, sort_keys=True, separators=(',', ':')) + '\n')
    temporary.replace(target)
    print(f'Updated {len(data) - 1} models in {target}')
