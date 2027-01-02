#!/usr/bin/env python3
"""Build an explicitly non-beta Linux candidate with checksums and license records."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile

ROOT=Path(__file__).resolve().parent.parent

def command(*args):
    return subprocess.check_output(args,cwd=ROOT,text=True,env={**os.environ,'LC_ALL':'C'}).strip()

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cuda',action='store_true')
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    if platform.system()!='Linux' or platform.machine()!='x86_64':parser.error('candidate packaging is currently validated only on x86_64 Linux')
    output=args.output.resolve();output.mkdir(parents=True,exist_ok=False)
    build=['cargo','build','--release','--locked','--offline','-p','cog-service']
    for binary in ('cog-service','cog-measure','cog-soak'):build+=['--bin',binary]
    if args.cuda:build+=['--features','cuda']
    subprocess.run(build,cwd=ROOT,check=True)
    bundle=output/'cog-candidate';(bundle/'bin').mkdir(parents=True)
    libraries={}
    for binary in ('cog-service','cog-measure','cog-soak'):
        destination=bundle/'bin'/binary;shutil.copyfile(ROOT/'target/release'/binary,destination);destination.chmod(0o755)
        libraries[binary]=command('ldd',str(destination))
        if 'not found' in libraries[binary]:raise RuntimeError('unresolved runtime library')
    for name in ('README.md','LICENSE'):
        shutil.copyfile(ROOT/name,bundle/name)
    (bundle/'config').mkdir()
    for name in ('mock-service.json','cuda-service.json'):shutil.copyfile(ROOT/'config'/name,bundle/'config'/name)
    shutil.copytree(ROOT/'docs',bundle/'docs',ignore=shutil.ignore_patterns('benchmarks'))
    metadata=json.loads(command('cargo','metadata','--offline','--locked','--format-version','1','--filter-platform','x86_64-unknown-linux-gnu'))
    licenses=[]
    for package in metadata['packages']:
        root=Path(package['manifest_path']).parent
        files={p for pattern in ('LICENSE*','COPYING*','NOTICE*','license*') for p in root.glob(pattern) if p.is_file() and p.resolve().is_relative_to(root.resolve())}
        if package.get('license_file'):
            candidate=(root/package['license_file']).resolve()
            if candidate.is_relative_to(root.resolve()) and candidate.is_file():files.add(candidate)
        directory=bundle/'third-party'/f"{package['name']}-{package['version']}"
        directory.mkdir(parents=True,exist_ok=True)
        for source in files:shutil.copyfile(source,directory/source.name)
        licenses.append({'name':package['name'],'version':package['version'],'license':package.get('license'),
                         'license_files':sorted(p.name for p in files),'source':package.get('source')})
    (bundle/'DEPENDENCIES.json').write_text(json.dumps(licenses,indent=2)+'\n')
    manifest={'status':'candidate_not_beta','commit':command('git','rev-parse','HEAD'),'dirty':bool(command('git','status','--porcelain')),
              'rustc':command('rustc','--version'),'architecture':platform.machine(),'kernel_build_host':platform.release(),
              'libc_build_host':platform.libc_ver(),'cuda':args.cuda,'audit_writer':'single_record','dynamic_libraries':libraries,
              'performance_gate':'open','24_hour_gate':'not_claimed','fresh_host_gate':'not_claimed',
              'dependency_license_inventory':'workspace resolution superset; inspect before distribution'}
    (bundle/'MANIFEST.json').write_text(json.dumps(manifest,indent=2)+'\n')
    shutil.copyfile(ROOT/'scripts/check-runtime.py',bundle/'check-runtime.py')
    (bundle/'check-runtime.py').chmod(0o755)
    (bundle/'RUNNING.md').write_text('''# Candidate package

This is a same-architecture Linux candidate, not an approved beta release.
Run `./check-runtime.py --manifest MANIFEST.json` for architecture, libc,
loader and sandbox preflight; Python 3 is required. Run `./check-package.sh` after unpacking. It verifies checksums, starts the
sandboxed mock demo and performs a short reliability check in temporary storage.
Use `./check-package.sh --hardware` only for a CUDA package on the validated GPU
host. All modes require /usr/bin/bwrap, permitted user namespaces, Unix sockets,
and the dynamic libraries recorded in MANIFEST.json. The runtime profile mounts
/usr and uses /lib and /lib64 symlinks; other layouts are not yet validated.

No dependency or GPU driver is downloaded/installed by this package. CUDA builds
require the host CUDA driver library even for a mock run because of dynamic
linking. Both source and dependency license records are included. Review the
license inventory before distribution; it is a workspace-resolution superset.

The 15% performance gate and 24-hour reliability gate are not asserted passed.
Do not replace host device/driver recovery procedures with a process restart.
''')
    (bundle/'check-package.sh').write_text('''#!/bin/sh
set -eu
cd "$(dirname "$0")"
sha256sum --check SHA256SUMS
python3 ./check-runtime.py --manifest MANIFEST.json
command -v bwrap >/dev/null
./bin/cog-service --config config/mock-service.json
check_dir=$(mktemp -d)
trap 'rm -rf "$check_dir"' EXIT HUP INT TERM
if test "${1:-}" = --hardware; then
    ./bin/cog-soak --cuda --seconds 3 --rate 20 --output "$check_dir/run"
else
    ./bin/cog-soak --seconds 2 --rate 20 --output "$check_dir/run"
fi
''');(bundle/'check-package.sh').chmod(0o755)
    checks=[]
    for path in sorted(bundle.rglob('*')):
        if path.is_file():checks.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.relative_to(bundle).as_posix()}")
    (bundle/'SHA256SUMS').write_text('\n'.join(checks)+'\n')
    archive=output/'cog-candidate.tar.gz'
    with tarfile.open(archive,'w:gz') as tar:tar.add(bundle,arcname='cog-candidate')
    (output/'archive.sha256').write_text(hashlib.sha256(archive.read_bytes()).hexdigest()+'  cog-candidate.tar.gz\n')
    print(json.dumps({'archive':str(archive),'files':len(checks),'status':'candidate_not_beta'}))

if __name__=='__main__':main()
