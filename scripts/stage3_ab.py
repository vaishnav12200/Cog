#!/usr/bin/env python3
"""Counterbalanced split/coalesced trials from copied, separately named binaries."""
import argparse
import datetime
from collections import Counter
import hashlib
import json
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
from stage3_analysis import validate, summarize

ROOT=Path(__file__).resolve().parent.parent

def run_command(*args):
    return subprocess.check_output(args,cwd=ROOT,text=True).strip()

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cuda',action='store_true')
    parser.add_argument('--processes',action='store_true')
    parser.add_argument('--audit',action='store_true')
    parser.add_argument('--audit-ab',action='store_true')
    parser.add_argument('--deadline-ab',action='store_true')
    parser.add_argument('--buffered-audit',action='store_true')
    parser.add_argument('--pairs',type=int,default=6)
    parser.add_argument('--samples',type=int,default=200)
    parser.add_argument('--warmup',type=int,default=50)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    if args.pairs<2 or args.pairs>20 or args.pairs%2 or not 1<=args.samples<=4096 or not 0<=args.warmup<=1000:
        parser.error('use an even 2..20 pairs, 1..4096 samples and 0..1000 warmup')
    if args.audit_ab and not args.audit:parser.error('--audit-ab requires --audit')
    if args.audit_ab and args.buffered_audit:parser.error('audit A/B requires an unmodified streamed baseline')
    if args.deadline_ab and args.audit_ab:parser.error('choose only one A/B experiment')
    if args.deadline_ab and args.audit and not args.buffered_audit:parser.error('deadline comparison requires the same improved audit writer in both variants')
    versions=('streamed','buffered') if args.audit_ab else (('timeout','poll') if args.deadline_ab else ('split','coalesced'))
    output=args.output.resolve(); output.mkdir(parents=True,exist_ok=False)
    binaries={}
    for version in versions:
        features=(['cuda'] if args.cuda else [])+(['coalesced-frames'] if version=='coalesced' else [])+(['buffered-audit'] if version=='buffered' or args.buffered_audit else [])+(['poll-deadlines'] if version=='poll' else [])
        build=['cargo','build','--no-default-features','--release','-p','cog-service','--bin','cog-measure','--offline']
        if features:build+=['--features',','.join(features)]
        subprocess.run(build,cwd=ROOT,check=True)
        path=output/f'cog-measure-{version}'
        shutil.copyfile(ROOT/'target/release/cog-measure',path);path.chmod(0o555)
        binaries[version]={'path':str(path),'sha256':hashlib.sha256(path.read_bytes()).hexdigest(),'features':features}
    metadata={'status':'diagnostic_not_release_acceptance','utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),
              'commit':run_command('git','rev-parse','HEAD'),'dirty':bool(run_command('git','status','--porcelain')),
              'cpu':next((line.split(':',1)[1].strip() for line in Path('/proc/cpuinfo').read_text().splitlines() if line.startswith('model name')),'unknown'),
              'kernel':platform.release(),'architecture':platform.machine(),'rustc':run_command('rustc','--version'),
              'experiment':'audit_record_output' if args.audit_ab else ('socket_deadlines' if args.deadline_ab else 'frame_writes'),'pairs':args.pairs,'samples':args.samples,'warmup':args.warmup,'binaries':binaries,
              'transport':'sandboxed_processes' if args.processes else 'socket_threads',
              'audit_subscriber':'json_stderr' if args.audit else 'none','trials':[]}
    if args.cuda:metadata['gpu']=run_command('nvidia-smi','--query-gpu=name,driver_version,memory.total','--format=csv')
    def snapshot():
        if not args.cuda:return None
        try:return run_command('nvidia-smi','--query-gpu=clocks.current.sm,clocks.current.memory,temperature.gpu,pstate','--format=csv')
        except subprocess.CalledProcessError:return 'unavailable'
    reference_ledger=None
    for pair in range(args.pairs):
        order=list(versions) if pair%2==0 else list(reversed(versions))
        for version in order:
            artifact=binaries[version]; path=Path(artifact['path'])
            if hashlib.sha256(path.read_bytes()).hexdigest()!=artifact['sha256']:raise RuntimeError('benchmark binary changed')
            invocation=[str(path),'--samples',str(args.samples),'--warmup',str(args.warmup)]
            for enabled,flag in [(args.cuda,'--cuda'),(args.processes,'--processes'),(args.audit,'--audit')]:
                if enabled:invocation.append(flag)
            prefix=f'pair-{pair:02}-{version}'
            before=snapshot()
            with (output/f'{prefix}.jsonl').open('w') as results,(output/f'{prefix}.stderr.log').open('w') as log:
                subprocess.run(invocation,cwd=ROOT,stdout=results,stderr=log,check=True,timeout=300)
            rows=[json.loads(line) for line in (output/f'{prefix}.jsonl').read_text().splitlines()]
            validate(rows,False,args.samples,args.processes)
            comparisons,_,_=summarize(rows)
            event_count=0
            if args.audit:
                ledger=Counter()
                for line in (output/f'{prefix}.stderr.log').read_text().splitlines():
                    event=json.loads(line)
                    identity={key:event.get(key) for key in ('message','operation','decision','error_category','session','tenant','tenant_id')}
                    ledger[json.dumps(identity,sort_keys=True)]+=1
                if reference_ledger is None:reference_ledger=ledger
                if ledger!=reference_ledger:raise RuntimeError('audit event ledger changed between variants')
                event_count=sum(ledger.values())
                metadata['reference_audit_event_ledger']=[dict(json.loads(key),count=count) for key,count in sorted(ledger.items())]

            metadata['trials'].append({'pair':pair,'order':order,'version':version,'file':f'{prefix}.jsonl',
                                       'audit_events':event_count,'gpu_before':before,'gpu_after':snapshot(),'comparisons':comparisons})
            (output/'progress.json').write_text(json.dumps(metadata,indent=2)+'\n')
    comparison=[]
    for elements in ((65536,),(32,65536)):
        pairs=[]
        for pair in range(args.pairs):
            trials=[t for t in metadata['trials'] if t['pair']==pair]
            rates={t['version']:next(c['socket_median_jobs_s'] for c in t['comparisons'] if tuple(c['elements'])==elements) for t in trials}
            pairs.append(rates[versions[1]]/rates[versions[0]]-1)
        comparison.append({'elements':elements,'candidate':versions[1],'baseline':versions[0],'candidate_socket_throughput_changes':pairs,
                           'median_change':statistics.median(pairs),'min_change':min(pairs),'max_change':max(pairs)})
    metadata['ab_comparisons']=comparison
    (output/'summary.json').write_text(json.dumps(metadata,indent=2)+'\n')
    print(json.dumps(comparison,indent=2))

if __name__=='__main__':main()
