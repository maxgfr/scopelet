#!/usr/bin/env python3
"""Offline engine measurements. No models. Fresh, immutable output directory.

Measures one or more Scopelet binaries on the same synthetic workloads: a 3 MB
log, a 12,000-row JSONL table, an aggregate query, a 400-file repository search,
a paged recovery from a stored original and, with --stress, a stream just under
the 32 MiB capture limit and logs of 100k, 250k and 500k lines. Arms alternate order every repetition so neither
binary always runs on a warm OS cache. Wall time and peak resident size come
from /usr/bin/time. Every arm must produce identical bytes on every case, so a
candidate that changes the output fails the run instead of looking faster.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import tempfile
import time

import content


def sha(data):
    return hashlib.sha256(data).hexdigest()


def fixtures(root, stress=False):
    root.mkdir()
    (root/'small').write_bytes(b'small exact output\r\n')
    (root/'rejected').write_text('é'*6000)
    log = ''.join(f'progress {i:05d} '+ 'x'*300+'\n' for i in range(10000))
    (root/'log').write_text(log+'error: late failure\nfinal\n')
    rows = [{'id':i,'status':'failed' if i % 10 == 0 else 'passed','suite':i%4,'payload':'stable '*20} for i in range(12000)]
    (root/'rows').write_text('\n'.join(json.dumps(row, separators=(',',':')) for row in rows))
    repo=root/'repo';repo.mkdir()
    for i in range(400):
        (repo/f'{i:05d}.txt').write_text(f'file {i}\n'+'ordinary line\n'*100+('needle\n' if i%40==0 else ''))
    (root/'recovery').write_text(''.join(f'line {i:05d} original\r\n' for i in range(90000)))
    cases = {
        'small': (['compress'], root/'small'),
        'rejected': (['compress'], root/'rejected'),
        'log': (['compress'], root/'log'),
        'json_table': (['compress'], root/'rows'),
        'aggregate': (['query','--file',str(root/'rows'),'--format','jsonl','--filter','/status','--equals','"failed"','--group','/suite'], None),
        'repo': (['query','--repo',str(repo),'--find','needle','--count'], None),
        'recovery': ([], None),
    }
    if stress:
        (root/'limit').write_text(('ordinary '+'x'*621+'\n')*53000+'error: boundary\n')
        assert (root/'limit').stat().st_size <= 32*1024*1024
        cases['limit_32m']=(['compress'],root/'limit')
        # Line count, not bytes, bounds selection memory: distinct short lines
        # with a rare failure, around the automatic line limit.
        for count in MANY_LINES:
            path=root/f'lines_{count}'
            path.write_text(many_lines(count))
            cases[f'many_lines_{count//1000}k']=(['compress'],path)
    return cases


MANY_LINES=(100_000,250_000,500_000)


def many_lines(count):
    return ''.join(f'{i:07d} worker={i%16} processed item {i*7919%1000003} ok\n' if i!=count*2//3
                   else f'{i:07d} worker={i%16} error: item {i} failed checksum\n' for i in range(count-1))+'done\n'


def measure(binary, args, stdin, cache):
    command=[str(binary),'--cache-dir',str(cache),*args]
    env=os.environ.copy()
    timer=['/usr/bin/time','-l'] if platform.system()=='Darwin' else ['/usr/bin/time','-v']
    start=time.perf_counter()
    with open(stdin or os.devnull,'rb') as source:
        # A hang is a failed sample (exit 124), kept in the report like a crash.
        result=content.bounded(timer+command,120,stdin=source,env=env)
    elapsed=time.perf_counter()-start
    stderr=result.stderr.decode(errors='replace')
    pattern=r'(\d+)\s+maximum resident set size' if platform.system()=='Darwin' else r'Maximum resident set size \(kbytes\):\s*(\d+)'
    match=re.search(pattern,stderr)
    rss=int(match[1])*(1 if platform.system()=='Darwin' else 1024) if match else None
    return {'seconds':elapsed,'rss_bytes':rss,'exit_code':result.returncode,'stdout_sha256':sha(result.stdout),'output_bytes':len(result.stdout),
            'timed_out':getattr(result,'timed_out',False)}, result.stdout


def summarize(samples):
    seconds=sorted(s['seconds'] for s in samples)
    rss=[s['rss_bytes'] for s in samples if s['rss_bytes'] is not None]
    return {'median_seconds':statistics.median(seconds),'p95_seconds':seconds[max(0,math.ceil(.95*len(seconds))-1)],
            'median_rss_bytes':statistics.median(rss) if rss else None,
            'failures':sum(s['exit_code'] != 0 for s in samples),'samples':len(samples)}


def binary_version(path):
    return subprocess.run([str(path),'--version'],capture_output=True,text=True,timeout=30).stdout.strip()


# An arm's name is the name of files in the output directory: one component,
# never a path, that no filesystem reads as another one's.
ARM_NAME = re.compile(r'[A-Za-z0-9_][A-Za-z0-9._+-]*')


def parse_arm(text):
    """`NAME=PATH`, or a bare path named after its file."""
    name, sep, path = text.partition('=')
    if not sep:
        name, path = Path(text).name, text
    if not path or not ARM_NAME.fullmatch(name):
        raise argparse.ArgumentTypeError(f'expected NAME=PATH with a name of letters, digits and ._+-, got {text!r}')
    return name, Path(path)


def run(options):
    # Before anything is written.
    names=[name for name,_ in options.binary]
    for name in names:
        if not ARM_NAME.fullmatch(name):raise ValueError(f'not an arm name: {name!r}')
    # macOS keeps one file for two names that differ by case only: the second
    # binary would replace the first and be compared with itself.
    if len({name.casefold() for name in names})!=len(names):raise ValueError('arm names must be unique, whatever their case')
    out=options.out.resolve();out.mkdir(parents=True,exist_ok=False)
    frozen=out/'frozen';frozen.mkdir()
    binaries={}
    for name, source in options.binary:
        binaries[name]=frozen/name;shutil.copy2(source,binaries[name])
    versions={name:binary_version(path) for name,path in binaries.items()}
    report={'kind':'offline process measurements; not model tokens','platform':platform.platform(),
            'arms':names,'warmups':options.warmups,'repetitions':options.repetitions,'stress':options.stress,
            'cache_note':'cold means empty application cache, not flushed OS page cache',
            'binary_sha256':{k:sha(p.read_bytes()) for k,p in binaries.items()},'binary_version':versions,
            'cases':{},'output_mismatches':[]}
    with tempfile.TemporaryDirectory(prefix='scopelet-perf-') as temp:
        root=Path(temp);cases=fixtures(root/'fixtures',options.stress)
        if options.cases:
            selected=options.cases.split(',')
            if set(selected)-cases.keys():raise ValueError('unknown case')
            cases={key:cases[key] for key in selected}
        report['fixture_sha256']={str(p.relative_to(root/'fixtures')):sha(p.read_bytes()) for p in (root/'fixtures').rglob('*') if p.is_file()}
        for name,(args,stdin) in cases.items():
            for state in ['cold','warm']:
                key=f'{name}/{state}';report['cases'][key]={}
                first=None
                for rep in range(-options.warmups,options.repetitions):
                    hung=False
                    arms=list(names)
                    if rep%2:arms.reverse()
                    hashes={}
                    for arm in arms:
                        cache=root/f'cache-{arm}-{name}-{state}'
                        if state=='cold':shutil.rmtree(cache,ignore_errors=True)
                        actual_args=args
                        if name=='recovery':
                            raw=(root/'fixtures'/'recovery').read_bytes();blob=sha(raw)
                            (cache/'blobs').mkdir(parents=True,exist_ok=True)
                            (cache/'blobs'/blob).write_bytes(raw)
                            actual_args=['expand','blob:'+blob,'--start','70000','--end','70004']
                        sample,stdout=measure(binaries[arm],actual_args,stdin,cache)
                        if sample['exit_code']:
                            (out/f'{name}-{state}-{arm}-failure.stdout').write_bytes(stdout)
                        hashes[arm]=sample['stdout_sha256']
                        # A hang is recorded once, even in a warmup, and ends
                        # this state's runs: the next ones would hang as long.
                        hung|=sample.get('timed_out',False)
                        if rep>=0 or sample.get('timed_out'):
                            report['cases'][key].setdefault(arm,{'samples':[]})['samples'].append(sample)
                        if rep==options.repetitions-1 and arm in report['cases'][key]:
                            report['cases'][key][arm]['cache_bytes']=sum(p.stat().st_size for p in cache.rglob('*') if p.is_file())
                    # The same bytes from every arm, and from one repetition to
                    # the next: a lone arm has only itself to be compared with.
                    first=first or hashes[arms[0]]
                    if rep>=0 and set(hashes.values())!={first}:
                        report['output_mismatches'].append({'case':key,'repetition':rep,'stdout_sha256':hashes})
                    if hung:break
                for cell in report['cases'][key].values():cell['summary']=summarize(cell['samples'])
                print(json.dumps({'case':key,**{a:c['summary'] for a,c in report['cases'][key].items()}}),flush=True)
                (out/'report.json').write_text(json.dumps(report,indent=2)+'\n')
    return report


def main():
    p=argparse.ArgumentParser(description=__doc__,formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--binary',type=parse_arm,action='append',required=True,metavar='NAME=PATH',
                   help='an arm to measure; repeat to compare binaries on identical inputs')
    p.add_argument('--out',type=Path,required=True);p.add_argument('--repetitions',type=int,default=30)
    p.add_argument('--warmups',type=int,default=5);p.add_argument('--stress',action='store_true')
    p.add_argument('--cases',help='comma-separated subset for a component follow-up')
    options=p.parse_args()
    if options.repetitions<1 or options.warmups<0:p.error('positive repetitions and nonnegative warmups required')
    report=run(options)
    if report['output_mismatches'] or any(c['summary']['failures'] for case in report['cases'].values() for c in case.values()):raise SystemExit(1)

if __name__=='__main__':main()
