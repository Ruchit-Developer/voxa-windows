"""Run against the debug bundle after tests/meeting.sh. Uses a private test socket."""
import json, os, pathlib, socket, subprocess, tempfile, time
root = pathlib.Path(__file__).resolve().parents[1]
exe = root/'target/debug/Voxa.app/Contents/MacOS/voxa'
audio = root/'target/meeting-test'
def cli(*args):
    return json.loads(subprocess.check_output([exe,*args],text=True,timeout=90))
def mcp(*args):
    requests=[
        ('initialize',{'protocolVersion':'2025-06-18','clientInfo':{'name':'test','version':'1'},'capabilities':{}}),
        ('notifications/initialized',{}),
        ('tools/list',{}),
        ('tools/call',{'name':'summarize','arguments':{'text':'We decided to launch Monday. I will call Chris.'}}),
        ('tools/call',{'name':'cleanup','arguments':{'text':'what is your name question mark'}}),
        ('tools/call',{'name':'transcribe','arguments':{'file':'../p7-es.aiff'}}),
    ]
    if args: requests.append(('tools/call',{'name':'transcribe','arguments':{'file':'a.wav'}}))
    data=''.join(json.dumps({'jsonrpc':'2.0','method':m,'params':p,**({} if m.startswith('notifications') else {'id':i})})+'\n' for i,(m,p) in enumerate(requests))
    output=subprocess.check_output([exe,'mcp',*args],input=data,text=True,timeout=120)
    replies={d['id']:d['result'] for d in map(json.loads,output.splitlines())}
    assert len(replies)==len(requests)-1 and replies[0]['protocolVersion']=='2025-06-18'
    assert len(replies[2]['tools'])==(4 if args else 2)
    assert 'Follow-ups' in replies[3]['content'][0]['text']
    assert '?' in replies[4]['content'][0]['text']
    assert replies[5]['isError']
    if args: assert 'Monday' in replies[6]['content'][0]['text']
def http(path,method,url,body):
    data=json.dumps(body).encode()
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(90)
        s.connect(str(path))
        s.sendall(f'{method} /v1/{url} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {len(data)}\r\n\r\n'.encode()+data)
        headers,reply=s.makefile('rb').read().split(b'\r\n\r\n',1)
        return int(headers.split()[1]),json.loads(reply)
assert 'Decisions' in cli('summarize','We agreed to wait.')['summary']
assert 'Monday' in cli('transcribe',audio/'a.wav')['text']
mcp()
mcp('--audio-dir',audio)
print('CLI and MCP checks passed',flush=True)
with tempfile.TemporaryDirectory(dir='/private/tmp') as home:
    sock=pathlib.Path(home)/'.voxa/api.sock'
    p=subprocess.Popen([exe,'serve','--audio-dir',audio],env={**os.environ,'HOME':home})
    try:
        for _ in range(100):
            if sock.exists() or p.poll()!=None:break
            time.sleep(0.05)
        assert sock.stat().st_mode & 0o777==0o600
        assert http(sock,'GET','health',{})==(200,{'ready':True,'audio':True})
        assert http(sock,'POST','meeting',{'file':'../p7-es.aiff'})[0]==400
        assert 'Follow-ups' in http(sock,'POST','summarize',{'text':'I will email the team.'})[1]['summary']
        assert http(sock,'POST','history',{})[0]==400
    finally:
        p.terminate()
        p.wait(timeout=10)
print('Private HTTP API checks passed')
