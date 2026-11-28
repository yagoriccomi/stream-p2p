"""Windows T03 click regression. Run from checkout with python native/tools/lobby_voice.py EXE NEW_OUT tone|off.
Requires pywin32, Tk, Node and the project's installed server dependencies.
"""
import ctypes
import os
from pathlib import Path
import socket
import subprocess as sp
import sys
import time
import urllib.request

import win32api
import win32gui as gui
import win32process
import json
import tkinter as tk

ctypes.windll.user32.SetProcessDPIAware()
exe, out = (Path(arg).resolve() for arg in sys.argv[1:3])
voice = sys.argv[3] if len(sys.argv) > 3 else "tone"
assert voice in ("off", "tone")
out.mkdir(parents=True, exist_ok=False)
with socket.socket() as sock:
    sock.bind(('127.0.0.1', 0))
    port = sock.getsockname()[1]
url = f'http://127.0.0.1:{port}'
env = dict(os.environ, PORT=str(port), SP2P_BIND_IP='127.0.0.1', LOCALAPPDATA=str(out/'profile'), SLINT_SCALE_FACTOR='1')
procs = []

def spawn(args, **kwargs):
    p = sp.Popen(args, env=env, **kwargs)
    procs.append(p)
    return p

def wait_for(check):
    for _ in range(100):
        if value := check():
            return value
        time.sleep(.1)
    raise AssertionError(check)

def window():
    handles = []
    gui.EnumWindows(lambda h, _: handles.append(h) if gui.IsWindowVisible(h) and gui.GetClientRect(h)[2] > 800 and win32process.GetWindowThreadProcessId(h)[1] == app.pid else None, None)
    return max(handles, key=lambda h: gui.GetClientRect(h)[2], default=None)

def click(x, y, *, fixed_y=False):
    gui.ShowWindow(hwnd, 3)
    gui.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 3)
    ctypes.windll.user32.SetForegroundWindow(hwnd)
    time.sleep(.3)
    _, _, w, h = gui.GetClientRect(hwnd)
    point = win32api.MAKELONG(x + (w-1280)//2, y if fixed_y else y + max(0,(h-800)//2))
    started = time.monotonic()
    for msg, state in [(0x200,0),(0x201,1),(0x202,0)]: gui.PostMessage(hwnd,msg,state,point)
    time.sleep(.5)
    return started


root=tk.Tk();root.title('T03 synthetic');tk.Label(root,text='T03 synthetic source',font=('Arial',32)).pack();root.update();source=gui.GetAncestor(root.winfo_id(),2)
assert win32process.GetWindowThreadProcessId(source)[1]==os.getpid()
os.chdir(Path(__file__).resolve().parents[2])
(out/'bind.cjs').write_text("const n=require('net'),l=n.Server.prototype.listen;n.Server.prototype.listen=function(p,cb){return l.call(this,Number(p),'127.0.0.1',cb)}")
try:
    with (out/'bind.cjs').open('a') as js: js.write(";const ws=require(require.resolve('ws',{paths:[process.cwd()]}));const send=ws.prototype.send;ws.prototype.send=function(msg,...a){try{const v=JSON.parse(msg);if(v.type==='session')require('fs').writeFileSync(process.env.T03_STATE,JSON.stringify(v.session))}catch{}return send.call(this,msg,...a)}")
    env['T03_STATE']=str(out/'room.json')
    server = spawn(['node','-r',str(out/'bind.cjs'),'server/index.js'], stdout=sp.DEVNULL)
    def ready():
        try:
            with urllib.request.urlopen(url, timeout=.5): return True
        except OSError: return False
    wait_for(ready)
    def tab(label):
        gui.ShowWindow(hwnd, 3)
        gui.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 3)
        ctypes.windll.user32.SetForegroundWindow(hwnd)
        time.sleep(.3)
        import subprocess
        ps=f"[Console]::OutputEncoding=[Text.UTF8Encoding]::new();Add-Type -AssemblyName UIAutomationClient; $e=[Windows.Automation.AutomationElement]::FromHandle([intptr]{hwnd});$b=$e.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition) | ? {{$_.Current.Name -eq '{label}'}} | select -First 1;$r=$b.Current.BoundingRectangle; if (!$b -or $r.Width -le 0) {{ throw 'controle ausente' }};[int]($r.X+$r.Width/2);[int]($r.Y+$r.Height/2)"
        print("click",ascii(label),flush=True);x,y=map(int,subprocess.check_output(['powershell','-NoProfile','-Command',ps]).split());x,y=gui.ScreenToClient(hwnd,(x,y));return click(x-(gui.GetClientRect(hwnd)[2]-1280)//2,y,fixed_y=True)
    apps=[]
    for name in ['Alpha','Beta']:
        env['LOCALAPPDATA']=str(out/name)
        env['SP2P_UI']='screen=home';app=spawn([exe,'--ui','--server',url,'--name',name,'--window',str(source),'--audio','off','--voice',voice],stderr=open(out/(name+'.log'),'w'))
        hwnd=wait_for(window);apps.append((app,hwnd,name));gui.ShowWindow(hwnd,3);time.sleep(1)
        if name=='Alpha':
            started = tab('Transmitir')
            wait_for(lambda: (out/'room.json').exists())
            elapsed = time.monotonic() - started
            print('invite seconds', elapsed, flush=True)
            assert elapsed <= 3, elapsed
            code=json.loads((out/'room.json').read_text())['code'];print('room',code);continue
        click(710,621,fixed_y=True);click(485,255)
        for c in code:
            key=win32api.VkKeyScan(c)&255;scan=win32api.MapVirtualKey(key,0)<<16;gui.PostMessage(hwnd,256,key,scan|1);gui.PostMessage(hwnd,257,key,scan|-0x3fffffff);time.sleep(.1)
        click(485,665);wait_for(lambda: len(json.loads((out/'room.json').read_text())['members'])==2);root.update()
    def state(): return json.loads((out/'room.json').read_text())
    before=state(); assert len(before['members'])==2 and not before.get('presenterId'); ids=lambda st: sorted(m['id'] for m in st['members']); print('source HWND',source,flush=True)
    results=[]
    for phase in ['lobby','video']:
        app,hwnd,name=apps[0]
        if phase=='video':
            if voice == 'tone':
                tab('Mostrar tela')
                tab('Fechar')
                assert not state().get('presenterId') and ids(state()) == ids(before)
            tab('Mostrar tela')
            assert gui.GetWindowText(source) == 'T03 synthetic'
            assert win32process.GetWindowThreadProcessId(source)[1] == os.getpid()
            tab('Janela: T03 synthetic')
            tab('Começar a transmitir')
            wait_for(lambda: state().get('presenterId') == before['ownerId'])
            assert state()['code'] == code and ids(state()) == ids(before)
        time.sleep(12);p=out/phase;p.mkdir(exist_ok=True);result=sp.run([sys.executable,str(Path(__file__).with_name('lobby_voice_meter.py')),str(p),*[str(g.pid) for g,h,n in apps],voice]);results.append(result.returncode)
        if phase == 'video':
            read_pids = lambda stage: json.loads((out/stage/'rx-peaks.json').read_text())['pids']
            assert read_pids('lobby') == read_pids('video')
    assert results==[0,0],results
    print('OK bilateral',voice,flush=True)
finally:
    for p in reversed(procs):
        if p.poll() is None:
            sp.run(['taskkill','/T','/F','/PID',str(p.pid)],stdout=sp.DEVNULL,stderr=sp.DEVNULL)
