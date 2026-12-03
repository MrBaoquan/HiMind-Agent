"""Real studio stdio directory baseline. Uses only an isolated managed output."""
import argparse, hashlib, json, math, pathlib, statistics, subprocess, time

p=argparse.ArgumentParser()
p.add_argument('--plugin',required=True);p.add_argument('--output',required=True)
p.add_argument('--workspace',required=True);p.add_argument('--samples',type=int,default=30)
args=p.parse_args();binary=pathlib.Path(args.plugin).resolve(strict=True)
output=pathlib.Path(args.output).resolve();output.mkdir(parents=True,exist_ok=True)
workspace=pathlib.Path(args.workspace).resolve();workspace.mkdir(parents=True,exist_ok=True)
metadata=workspace/'.himind-media'
for number in range(500):
    directory=metadata/'projects'/f'project-{number:04d}';directory.mkdir(parents=True,exist_ok=True)
    file=directory/'project.json'
    if not file.exists():file.write_text(json.dumps({'id':f'project-{number:04d}','name':f'Project {number}', 'updated_at':f'2026-12-01T00:{number//60:02d}:{number%60:02d}Z','recipe':{'data':'x'*65536}}),encoding='utf-8')
directory=metadata/'artifacts';directory.mkdir(parents=True,exist_ok=True)
for number in range(2000):
    file=directory/f'artifact-{number:04d}.json'
    if not file.exists():file.write_text(json.dumps({'artifact_id':f'artifact-{number:04d}','project_id':f'project-{number%500:04d}','path':f'fake-{number}.mp4','kind':'video/mp4','ready':True,'size':1234,'created_at':'2026-12-01T00:00:00Z'}),encoding='utf-8')
rows=[]
for scenario,method,params in [('projects','media.workbench.project.list',{'workspace_root':str(workspace),'limit':50}),('project-detail','media.workbench.project.get',{'workspace_root':str(workspace),'project_id':'project-0001'})]:
    for index in range(args.samples+3):
        request=(json.dumps({'jsonrpc':'2.0','id':index,'method':method,'params':params})+'\n').encode()
        start=time.perf_counter_ns()
        result=subprocess.run([str(binary)],input=request,capture_output=True,cwd=binary.parent.parent,timeout=30,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
        elapsed=(time.perf_counter_ns()-start)/1e6
        parsed=json.loads(result.stdout)
        if index>=3:rows.append({'scenario':scenario,'ms':elapsed,'request_bytes':len(request),'response_bytes':len(result.stdout),'error':parsed.get('error'),'items':len(parsed.get('result',{}).get('items',[]))})
summaries=[]
for scenario in ['projects','project-detail']:
    selected=[row for row in rows if row['scenario']==scenario];times=sorted(row['ms'] for row in selected)
    summaries.append({'scenario':scenario,'n':len(times),'p50_ms':statistics.median(times),'p95_ms':times[math.ceil(.95*len(times))-1],'response_bytes':selected[0]['response_bytes'],'items':selected[0]['items'],'errors':sum(bool(row['error']) for row in selected)})
report={'kind':'actual standalone plugin, 500 projects with 64KiB recipes and 2000 artifact metadata; no native UI claim','binary_sha256':hashlib.file_digest(binary.open('rb'),'sha256').hexdigest(),'summary':summaries,'rows':rows}
(output/'result.json').write_text(json.dumps(report,indent=2),encoding='utf-8')
print(json.dumps(summaries))
