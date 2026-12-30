#!/usr/bin/env python3
"""Run the initial direct/socket measurement layer and preserve its evidence."""
import argparse
import datetime
import json
from pathlib import Path
import platform
import statistics
import subprocess

ROOT = Path(__file__).resolve().parent.parent

def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cuda', action='store_true')
    parser.add_argument('--samples', type=int, default=100)
    parser.add_argument('--warmup', type=int, default=10)
    parser.add_argument('--output', type=Path, default=ROOT / 'target/stage3-baseline')
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    build = ['cargo', 'build', '--release', '-p', 'cog-service', '--bin', 'cog-measure', '--offline']
    if args.cuda:
        build += ['--features', 'cuda']
    subprocess.run(build, cwd=ROOT, check=True)
    invocation = [str(ROOT / 'target/release/cog-measure'), '--samples', str(args.samples), '--warmup', str(args.warmup)]
    if args.cuda:
        invocation += ['--cuda']
    with (args.output / 'runs.jsonl').open('w') as output, (args.output / 'stderr.log').open('w') as errors:
        subprocess.run(invocation, cwd=ROOT, stdout=output, stderr=errors, check=True, timeout=300)
    rows = [json.loads(line) for line in (args.output / 'runs.jsonl').read_text().splitlines()]
    if len(rows) != 20 or any(not row['cleanup_ok'] for row in rows):
        raise RuntimeError('incomplete measurements or failed cleanup')
    comparisons = []
    for sizes in ([65536], [32, 65536]):
        matching = [row for row in rows if [t['elements'] for t in row['tenants']] == sizes]
        direct = [row['jobs_per_second'] for row in matching if row['mode'] == 'direct']
        ipc = [row['jobs_per_second'] for row in matching if row['mode'] == 'unix_socket_threads']
        ratio = statistics.median(ipc) / statistics.median(direct)
        comparisons.append({'elements': sizes, 'direct_median_jobs_s': statistics.median(direct),
                            'socket_median_jobs_s': statistics.median(ipc), 'throughput_loss_fraction': 1 - ratio,
                            'within_initial_15_percent_target': ratio >= .85})
    cpu = next((line.split(':', 1)[1].strip() for line in Path('/proc/cpuinfo').read_text().splitlines() if line.startswith('model name')), 'unknown')
    metadata = {'status': 'preliminary_not_release_evidence', 'utc': datetime.datetime.now(datetime.timezone.utc).isoformat(),
                'commit': command('git', 'rev-parse', 'HEAD'), 'dirty': bool(command('git', 'status', '--porcelain')),
                'kernel': platform.release(), 'architecture': platform.machine(), 'cpu': cpu,
                'rustc': command('rustc', '--version'), 'samples': args.samples, 'warmup': args.warmup,
                'build': 'release', 'audit_subscriber': 'none', 'transport': 'unix_socket_threads_without_sandbox',
                'comparisons': comparisons}
    if args.cuda:
        metadata['gpu'] = command('nvidia-smi', '--query-gpu=name,driver_version,memory.total', '--format=csv')
    (args.output / 'summary.json').write_text(json.dumps(metadata, indent=2) + '\n')
    print(json.dumps(metadata, indent=2))

if __name__ == '__main__':
    main()
