#!/usr/bin/env python3
"""Run a duration-qualified reliability check from a pinned executable snapshot."""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import platform
import shutil
import subprocess

ROOT=Path(__file__).resolve().parent.parent

def command(*args):
    return subprocess.check_output(args,cwd=ROOT,text=True).strip()

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cuda',action='store_true')
    parser.add_argument('--seconds',type=int,default=60)
    parser.add_argument('--rate',type=int,default=20)
    parser.add_argument('--fault',choices=['none','disconnect','revoke'],default='none')
    parser.add_argument('--log-bytes',type=int,default=1024*1024)
    parser.add_argument('--log-files',type=int,default=3)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    if not 1<=args.seconds<=86400 or not 1<=args.rate<=1000 or not 1024<=args.log_bytes<=64*1024*1024 or not 1<=args.log_files<=16:
        parser.error('duration 1..86400, rate 1..1000, log size 1024..64MiB, retention 1..16 required')
    output=args.output.resolve();output.mkdir(parents=True,exist_ok=False)
    build=['cargo','build','--release','--locked','--offline','-p','cog-service','--bin','cog-soak']
    if args.cuda:build+=['--features','cuda']
    subprocess.run(build,cwd=ROOT,check=True)
    binary=output/'cog-soak';shutil.copyfile(ROOT/'target/release/cog-soak',binary);binary.chmod(0o555)
    metadata={'status':'running','utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),
              'commit':command('git','rev-parse','HEAD'),'dirty':bool(command('git','status','--porcelain')),
              'kernel':platform.release(),'architecture':platform.machine(),'rustc':command('rustc','--version'),
              'binary_sha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'seconds':args.seconds,'rate':args.rate,
              'fault':args.fault,'cuda':args.cuda,'log_bytes':args.log_bytes,'log_files':args.log_files,
              'hardware_24h_gate':False}
    if args.cuda:metadata['gpu']=command('nvidia-smi','--query-gpu=name,driver_version,memory.total','--format=csv')
    (output/'metadata.json').write_text(json.dumps(metadata,indent=2)+'\n')
    invocation=[str(binary),'--seconds',str(args.seconds),'--rate',str(args.rate),'--fault',args.fault,
                '--log-bytes',str(args.log_bytes),'--log-files',str(args.log_files),'--output',str(output/'run')]
    if args.cuda:invocation+=['--cuda']
    interrupted=None
    with (output/'stdout.log').open('w') as stdout,(output/'stderr.log').open('w') as stderr:
        process=subprocess.Popen(invocation,cwd=ROOT,stdout=stdout,stderr=stderr,start_new_session=True)
        metadata['pid']=process.pid
        (output/'metadata.json').write_text(json.dumps(metadata,indent=2)+'\n')
        try:
            returncode=process.wait(timeout=args.seconds+120)
        except (subprocess.TimeoutExpired,KeyboardInterrupt) as exc:
            interrupted='timed_out' if isinstance(exc,subprocess.TimeoutExpired) else 'interrupted'
            process.terminate()
            try:returncode=process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill();returncode=process.wait()
    metadata['returncode']=returncode
    metadata['status']=interrupted or ('passed' if returncode==0 else 'failed')
    summary_path=output/'run/summary.json'
    if summary_path.exists():
        summary=json.loads(summary_path.read_text());metadata['summary']=summary
        metadata['hardware_24h_gate']=bool(returncode==0 and interrupted is None and args.cuda and args.seconds==86400 and args.fault=='none'
                                          and summary.get('status')=='passed' and summary.get('full_24_hour_interval'))
    if returncode==0 and not summary_path.exists():raise RuntimeError('run exited without summary')
    (output/'metadata.json').write_text(json.dumps(metadata,indent=2)+'\n')
    print(json.dumps(metadata,indent=2))
    if returncode or interrupted:raise SystemExit(1)

if __name__=='__main__':main()
