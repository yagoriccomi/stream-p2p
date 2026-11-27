// Windows: node e2e/native-t01.mjs native/target/release/native.exe
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const children = [], dir = mkdtempSync(path.join(tmpdir(), 't01-'));
function run(exe, args, env = {}) {
  const p = spawn(exe, args, { stdio: 'pipe', env: { ...process.env, ...env } });
  children.push(p);
  p.stderr.on('data', d => { p.errors = (p.errors ?? '') + d; });
  p.lines = [];
  createInterface({ input: p.stdout }).on('line', l => p.lines.push(l));
  p.send = v => p.stdin.write(JSON.stringify(v) + '\n');
  return p;
}
async function wait(label, check, ms = 20000) {
  const end = performance.now() + ms;
  while (performance.now() < end) {
    const dead = children.find(p => p.exitCode !== null);
    if (dead) throw Error(`${label}: exit ${dead.exitCode} ${dead.errors ?? ''}`);
    const result = check(); if (result) return result;
    await delay(10);
  }
  throw Error(`timeout: ${label}`);
}
function sessions(p) {
  return p.lines.filter(l => l.startsWith('Evento: ')).map(l => JSON.parse(l.slice(8))).filter(m => m.type === 'session');
}
try {
  // Use the actual server handler, binding only an ephemeral loopback port.
  const server = run(process.execPath, ['--input-type=module', '-e', `import net from 'node:net'; const listen = net.Server.prototype.listen; net.Server.prototype.listen = function() { return listen.call(this, 0, '127.0.0.1', () => console.log(this.address().port)); }; await import('./server/index.js');`], { TURN_URLS: '', CLOUDFLARE_API_TOKEN: '' });
  const base = 'http://127.0.0.1:' + await wait('server', () => server.lines.find(x => /^\d+$/.test(x)));
  const win = run('powershell.exe', ['-NoProfile','-STA','-Command', `Add-Type -AssemblyName System.Windows.Forms; $f=New-Object Windows.Forms.Form; $f.Text='T01 synthetic'; $f.Width=640; $f.Height=400; $timer=New-Object Windows.Forms.Timer; $timer.Interval=100; $timer.add_Tick({$f.BackColor=if($f.BackColor.Name -eq 'Blue'){'Green'}else{'Blue'}}); $timer.Start(); $f.add_Shown({[Console]::WriteLine($f.Handle.ToInt64())}); [Windows.Forms.Application]::Run($f)`]);
  const hwnd = Number(await wait('synthetic HWND', () => win.lines.find(x => /^[1-9]\d*$/.test(x))));
  const peer = (name, args) => run(path.resolve(process.argv[2]), ['--server',base,'--voice','off','--audio','off','--name',name,...args], { LOCALAPPDATA: path.join(dir,name), SP2P_BIND_IP: '127.0.0.1' });
  const host = peer('HostT01',['--ui','--window',String(hwnd)]);
  const ui = run('powershell.exe',['-NoProfile','-Command',`
    $ErrorActionPreference='Stop'; Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
    $proc=Get-Process -Id ${host.pid}; do { $proc.Refresh(); Start-Sleep -Milliseconds 20 } until ($proc.MainWindowHandle -ne 0)
    $root=[Windows.Automation.AutomationElement]::FromHandle($proc.MainWindowHandle)
    function element($pattern) {
      $timeout=[Diagnostics.Stopwatch]::StartNew(); do {
        $all=$root.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition)
        foreach($e in $all){if($e.Current.Name -cmatch $pattern -and $e.Current.BoundingRectangle.Width -gt 0){return $e}}
        Start-Sleep -Milliseconds 10
      } while($timeout.ElapsedMilliseconds -lt 6000); throw ("Missing $pattern : " + (($all | ForEach-Object {$_.Current.Name}) -join ","))
    }
    Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class T01Click { [DllImport("user32")] public static extern bool PostMessage(IntPtr h,int m,int w,int l); [DllImport("user32")] public static extern bool ScreenToClient(IntPtr h,ref System.Drawing.Point p); [DllImport("user32")] public static extern bool SetProcessDPIAware(); }' -ReferencedAssemblies System.Drawing
    [void][T01Click]::SetProcessDPIAware()
    function click($e){$b=$e.Current.BoundingRectangle; $pt=New-Object Drawing.Point([int]($b.X+$b.Width/2),[int]($b.Y+$b.Height/2)); $h=$proc.MainWindowHandle; [void][T01Click]::ScreenToClient($h,[ref]$pt); $l=$pt.X -bor ($pt.Y -shl 16); foreach($m in 512,513,514){[void][T01Click]::PostMessage($h,$m,[int]($m -eq 513),$l)}}
    $create=element '^Transmitir$'; $clock=[Diagnostics.Stopwatch]::StartNew(); click $create
    $label=element '^(?:.*sala: )?[a-z0-9]{4}-[a-z0-9]{2}$'; $ms=$clock.ElapsedMilliseconds
    Write-Output ("invite " + ($label.Current.Name.Split(' ')[-1]) + ' ' + $ms)
    [void][Console]::ReadLine(); click (element '^Mostrar tela$'); $go=element '^Come.*transmitir$'; Write-Output 'picker'
    [void][Console]::ReadLine(); click $go; [void][Console]::ReadLine()
  `]);
  const [,code,ms] = (await wait('visible invite', () => ui.lines.find(l => l.startsWith('invite ')))).split(' ');
  const inviteMs = Number(ms); assert.ok(inviteMs <= 3000, ms);
  const viewer = peer('ViewerT01',['--watch',code]);
  const before = await wait('viewer in idle room', () => sessions(viewer).find(m => m.session.members.length === 2));
  assert.equal(before.session.presenterId, null); assert.doesNotMatch(host.errors ?? '', /codificador:|formatos deste PC:/);
  const ids = before.session.members.map(m => m.id).sort();
  ui.stdin.write('open\n'); await wait('picker', () => ui.lines.includes('picker'));
  assert.equal(sessions(viewer).at(-1).session.presenterId, null);
  const publish = performance.now(); ui.stdin.write('start\n');
  await wait('same room streaming', () => sessions(viewer).some(m => m.session.code === code && m.session.presenterId === before.session.ownerId && JSON.stringify(m.session.members.map(x => x.id).sort()) === JSON.stringify(ids)));
  const stats = setInterval(() => viewer.send({cmd:'stats'}), 500);
  let frame;
  try { frame = await wait('decoded video', () => viewer.lines.filter(l => l.startsWith('{')).map(JSON.parse).find(v => v.fps > 0)); } finally { clearInterval(stats); }
  console.log(JSON.stringify({code, hwnd, ids, inviteMs, publishToVideoMs:Math.round(performance.now()-publish), fps:frame.fps, width:frame.w, height:frame.h}));
} finally {
  for (const p of children.reverse()) if (p.exitCode === null) p.kill();
  rmSync(dir,{recursive:true,force:true,maxRetries:10});
}
