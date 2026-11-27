"""Windows T03 click regression. Run from checkout with python join_clicks.py EXE OUT.
Requires pywin32, Pillow, Node and the project's installed server dependencies.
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
import win32ui
from PIL import Image

ctypes.windll.user32.SetProcessDPIAware()
ctypes.windll.user32.PrintWindow.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint]
exe, out = (Path(arg).resolve() for arg in sys.argv[1:3])
voice = sys.argv[3] if len(sys.argv) > 3 else "tone"
assert voice in ("off", "tone")
out.mkdir(parents=True, exist_ok=True)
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
    for _ in range(20):
        if value := check():
            return value
        time.sleep(.1)
    raise AssertionError(check)

def window():
    handles = []
    gui.EnumWindows(lambda h, _: handles.append(h) if gui.IsWindowVisible(h) and gui.GetClientRect(h)[2] > 800 and win32process.GetWindowThreadProcessId(h)[1] == app.pid else None, None)
    return max(handles, key=lambda h: gui.GetClientRect(h)[2], default=None)

def snap(name):
    assert win32process.GetWindowThreadProcessId(hwnd)[1] == app.pid
    _, _, w, h = gui.GetClientRect(hwnd)
    dc = gui.GetDC(hwnd)
    src = win32ui.CreateDCFromHandle(dc)
    mem = src.CreateCompatibleDC()
    bmp = win32ui.CreateBitmap()
    bmp.CreateCompatibleBitmap(src, w, h)
    mem.SelectObject(bmp)
    assert ctypes.windll.user32.PrintWindow(hwnd, mem.GetSafeHdc(), 3)
    Image.frombytes('RGB', (w,h), bmp.GetBitmapBits(True), 'raw', 'BGRX').save(out/f'{name}.png')
    mem.DeleteDC(); gui.ReleaseDC(hwnd,dc); gui.DeleteObject(bmp.GetHandle())

def click(x, y, *, fixed_y=False):
    gui.ShowWindow(hwnd, 3)
    gui.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 3)
    ctypes.windll.user32.SetForegroundWindow(hwnd)
    time.sleep(.3)
    _, _, w, h = gui.GetClientRect(hwnd)
    point = win32api.MAKELONG(x + (w-1280)//2, y if fixed_y else y + max(0,(h-800)//2))
    for msg, state in [(0x200,0),(0x201,1),(0x202,0)]: gui.PostMessage(hwnd,msg,state,point)
    time.sleep(.5)


try:
    server = spawn(['node','server/index.js'], stdout=sp.DEVNULL)
    def ready():
        try:
            with urllib.request.urlopen(url, timeout=.5): return True
        except OSError: return False
    wait_for(ready)
    host = spawn([exe,'--server',url,'--synth','--audio','off','--voice','off'], stdout=sp.PIPE, stderr=open(out/'host.log','w'), text=True)
    import queue, threading
    invites = queue.Queue()
    def drain():
        for line in host.stdout:
            if line.startswith('Convite: '): invites.put(line.strip().split('?code=')[-1])
    threading.Thread(target=drain,daemon=True).start()
    code = invites.get(timeout=30)
    app = spawn([exe,'--ui','--server',url,'--synth','--audio','off','--voice',voice], stderr=open(out/'app.log','w'))
    hwnd = wait_for(window)
    click(710,621,fixed_y=True); snap("00-form")
    click(485,665); snap("01-vazio")
    from PIL import ImageChops
    form, rejected = [Image.open(out/f"{name}.png") for name in ("00-form","01-vazio")]
    w,h = form.size; dx,dy=(w-1280)//2,max(0,(h-800)//2)
    def region(x,y,width,height): return (x+dx,y+dy,x+dx+width,y+dy+height)
    assert ImageChops.difference(form.crop(region(430,380,420,36)),rejected.crop(region(430,380,420,36))).getbbox()
    assert not ImageChops.difference(form.crop(region(405,450,470,155)),rejected.crop(region(405,450,470,155))).getbbox()
    click(485,255)
    for char in code:
        key = win32api.VkKeyScan(char) & 255
        scan = win32api.MapVirtualKey(key, 0) << 16
        gui.PostMessage(hwnd,0x100,key,scan|1); gui.PostMessage(hwnd,0x101,key,scan | -0x3fffffff)
    time.sleep(.2)
    click(485,665)
    def viewers():
        query = f"Get-CimInstance Win32_Process -Filter 'ParentProcessId={app.pid}' | Where-Object {{$_.CommandLine -match '--watch' -and $_.CommandLine -match '--voice {voice}'}} | Select-Object -ExpandProperty ProcessId"
        return sp.check_output(['powershell','-NoProfile','-Command',query]).split()
    def connected(count):
        wait_for(lambda: (out/'host.log').read_bytes().count('conexão direta'.encode()) >= count + 1)
    first, = wait_for(viewers); connected(1); snap("02-entrou")
    click(846,h-44,fixed_y=True); wait_for(lambda: not viewers()); assert host.poll() is None; snap("03-saiu")
    click(710,621,fixed_y=True); click(485,665); second, = wait_for(viewers); connected(2); assert second != first and host.poll() is None; snap("04-reentrou")
    print('PASS: vazio, entrada, saída isolada, reentrada')
finally:
    for p in reversed(procs):
        if p.poll() is None:
            sp.run(['taskkill','/T','/F','/PID',str(p.pid)],stdout=sp.DEVNULL,stderr=sp.DEVNULL)
