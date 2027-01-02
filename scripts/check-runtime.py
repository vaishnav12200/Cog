#!/usr/bin/env python3
"""Read-only runtime preflight; this is not fresh-host or beta acceptance."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess


def version(value):
    return tuple(int(part) for part in re.findall(r'\d+', value))

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--manifest',type=Path)
    parser.add_argument('--output',type=Path)
    args=parser.parse_args()
    manifest=json.loads(args.manifest.read_text()) if args.manifest else None
    checks=[]
    def add(name,passed,details):checks.append({'name':name,'passed':bool(passed),'details':details})
    add('linux',platform.system()=='Linux',platform.system())
    wanted=manifest['architecture'] if manifest else 'x86_64'
    add('architecture',platform.machine()==wanted,{'expected':wanted,'actual':platform.machine()})
    if manifest:
        expected_name,expected_version=manifest['libc_build_host'];name,current=platform.libc_ver()
        add('libc',name==expected_name and version(current)>=version(expected_version),{'expected_at_least':[expected_name,expected_version],'actual':[name,current]})
        for binary in ('cog-service','cog-measure','cog-soak'):
            path=args.manifest.resolve().parent/'bin'/binary
            try:
                result=subprocess.run(['ldd',str(path)],capture_output=True,text=True,timeout=10,env={**os.environ,'LC_ALL':'C'})
                add('libraries_'+binary,result.returncode==0 and 'not found' not in result.stdout,result.stdout.strip() or result.stderr.strip())
            except (OSError,subprocess.TimeoutExpired) as error:add('libraries_'+binary,False,str(error))
    add('bubblewrap_path',Path('/usr/bin/bwrap').is_file(),'/usr/bin/bwrap')
    add('checksum_tool',shutil.which('sha256sum') is not None,shutil.which('sha256sum'))
    command=['/usr/bin/bwrap','--unshare-all','--die-with-parent','--new-session','--ro-bind','/usr','/usr',
             '--symlink','usr/lib','/lib','--symlink','usr/lib64','/lib64','--proc','/proc','--dev','/dev',
             '--tmpfs','/tmp','--clearenv','--cap-drop','ALL','/usr/bin/true']
    try:
        result=subprocess.run(command,capture_output=True,text=True,timeout=10)
        add('sandbox_namespace_startup',result.returncode==0,result.stderr.strip() or 'profile started')
    except (OSError,subprocess.TimeoutExpired) as error:add('sandbox_namespace_startup',False,str(error))
    report={'schema':1,'scope':'runtime_preflight_only_not_fresh_host_acceptance',
            'passed':all(check['passed'] for check in checks),'checks':checks}
    if args.output:
        with args.output.open('x') as output:json.dump(report,output,indent=2);output.write('\n')
    print(json.dumps(report,indent=2))
    if not report['passed']:raise SystemExit(1)

if __name__=='__main__':main()
