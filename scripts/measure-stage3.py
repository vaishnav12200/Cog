#!/usr/bin/env python3
"""Run the initial direct/socket measurement layer and preserve its evidence."""
import argparse
import datetime
import json
from pathlib import Path
import platform
from stage3_analysis import validate, summarize
import subprocess

ROOT = Path(__file__).resolve().parent.parent

def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cuda', action='store_true')
    parser.add_argument('--processes', action='store_true')
    parser.add_argument('--audit', action='store_true')
    parser.add_argument('--legacy-audit', action='store_true')
    parser.add_argument('--unprofiled-only', action='store_true')
    parser.add_argument('--balanced', action='store_true')
    parser.add_argument('--coalesced-frames', action='store_true')
    parser.add_argument('--profile-every', type=int, default=1)
    parser.add_argument('--profile-capacity', type=int, default=4096)
    parser.add_argument('--samples', type=int, default=100)
    parser.add_argument('--warmup', type=int, default=10)
    parser.add_argument('--output', type=Path, default=ROOT / 'target/stage3-baseline')
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    build = ['cargo', 'build', '--release', '-p', 'cog-service', '--bin', 'cog-measure', '--offline']
    if args.legacy_audit:
        build += ['--no-default-features']
    if args.cuda:
        build += ['--features', 'cuda']
    if args.coalesced_frames:
        build += ['--features', 'coalesced-frames']
    subprocess.run(build, cwd=ROOT, check=True)
    invocation = [str(ROOT / 'target/release/cog-measure'), '--samples', str(args.samples), '--warmup', str(args.warmup)]
    if args.cuda:
        invocation += ['--cuda']
    if args.balanced:
        invocation += ['--balanced']
    for enabled,flag in [(args.processes,'--processes'),(args.audit,'--audit'),(args.unprofiled_only,'--unprofiled-only')]:
        if enabled: invocation.append(flag)
    invocation += ['--profile-every', str(args.profile_every), '--profile-capacity', str(args.profile_capacity)]
    with (args.output / 'runs.jsonl').open('w') as output, (args.output / 'stderr.log').open('w') as errors:
        subprocess.run(invocation, cwd=ROOT, stdout=output, stderr=errors, check=True, timeout=300)
    rows = [json.loads(line) for line in (args.output / 'runs.jsonl').read_text().splitlines()]
    validate(rows, args.balanced, args.samples,args.processes,not args.unprofiled_only)
    comparisons, phases, overhead = summarize(rows)
    cpu = next((line.split(':', 1)[1].strip() for line in Path('/proc/cpuinfo').read_text().splitlines() if line.startswith('model name')), 'unknown')
    metadata = {'status': 'preliminary_not_release_evidence', 'utc': datetime.datetime.now(datetime.timezone.utc).isoformat(),
                'commit': command('git', 'rev-parse', 'HEAD'), 'dirty': bool(command('git', 'status', '--porcelain')),
                'kernel': platform.release(), 'architecture': platform.machine(), 'cpu': cpu,
                'rustc': command('rustc', '--version'), 'samples': args.samples, 'warmup': args.warmup,
                'audit_writer': 'streamed' if args.legacy_audit else 'single_record',
                'frame_writes': 'coalesced' if args.coalesced_frames else 'split',
                'build': 'release', 'audit_subscriber': 'json_stderr' if args.audit else 'none', 'transport': 'sandboxed_unix_socket_processes' if args.processes else 'unix_socket_threads_without_sandbox',
                'comparisons': comparisons, 'phase_medians': phases, 'profiling_overhead': overhead,
                'balanced': args.balanced, 'profile_every': args.profile_every, 'profile_capacity': args.profile_capacity}
    if args.cuda:
        metadata['gpu'] = command('nvidia-smi', '--query-gpu=name,driver_version,memory.total', '--format=csv')
    (args.output / 'summary.json').write_text(json.dumps(metadata, indent=2) + '\n')
    print(json.dumps(metadata, indent=2))

if __name__ == '__main__':
    main()
