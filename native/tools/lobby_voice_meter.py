import sys, subprocess, json, time, ctypes as c, uuid
from pathlib import Path
out=Path(sys.argv[1]);parents=list(map(int,sys.argv[2:-1]));import win32com.client
wmi=win32com.client.GetObject('winmgmts:');kids=[list(wmi.ExecQuery(f'SELECT ProcessId,CommandLine FROM Win32_Process WHERE ParentProcessId={pid} AND Name="native.exe"')) for pid in parents];assert all(len(k)==1 for k in kids);ids=[int(k[0].ProcessId) for k in kids];print('media',ids,[k[0].CommandLine for k in kids],flush=True)
P=c.c_void_p; U=c.c_uint; L=c.c_long
G=lambda s:(c.c_ubyte*16).from_buffer_copy(uuid.UUID(s).bytes_le)
def call(p,i,types,*args):
 f=c.cast(p,c.POINTER(c.POINTER(P)))[0][i];r=c.WINFUNCTYPE(L,P,*types)(f)(p,*args);assert r>=0,(i,hex(r&0xffffffff))
def qi(p,s):
 q=P();call(p,0,[P,c.POINTER(P)],G(s),c.byref(q));return q
e=P();r=c.windll.ole32.CoCreateInstance(G('BCDE0395-E52F-467C-8E3D-C4579291692E'),None,1,G('A95664D2-9614-4F35-A746-DE8DB63617E6'),c.byref(e));assert r==0
meters={};collection=P();call(e,3,[U,U,c.POINTER(P)],0,1,c.byref(collection));n=U();call(collection,3,[c.POINTER(U)],c.byref(n));
for j in range(n.value):
 d=P();call(collection,4,[U,c.POINTER(P)],j,c.byref(d));m=P();call(d,3,[P,U,P,c.POINTER(P)],G('77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F'),23,None,c.byref(m));a=P();call(m,5,[c.POINTER(P)],c.byref(a));num=U();call(a,3,[c.POINTER(U)],c.byref(num))
 for i in range(num.value):
  s=P();call(a,4,[U,c.POINTER(P)],i,c.byref(s));s2=qi(s,'bfb7ff88-7239-4fc9-8fa2-07c950be9c6d');pid=U();call(s2,14,[c.POINTER(U)],c.byref(pid));
  if pid.value in ids: meters.setdefault(pid.value,[]).append(qi(s,'C02216F6-8C67-4B5B-9D00-D008E73E0064'))
rows=[]
for i in range(30):
 row={}
 for pid,ms in meters.items():
  vals=[]
  for m in ms:
   v=c.c_float();call(m,3,[c.POINTER(c.c_float)],c.byref(v));vals.append(v.value)
  row[pid]=max(vals)
 rows.append(row);time.sleep(.1)
(out/'rx-peaks.json').write_text(json.dumps(dict(pids=ids,peaks=rows)));print('audio maxima',{pid:max(r.get(pid,0) for r in rows) for pid in ids},flush=True);assert (all(sum(r.get(pid,0)>.001 for r in rows)>=5 for pid in ids) if sys.argv[-1]=='tone' else all(r.get(pid,0)<=.001 for r in rows for pid in ids))
