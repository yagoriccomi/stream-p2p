"""Probe actual encoded frame production on loopback. Pass a release native.exe."""
import json
import subprocess
import sys
import time


def probe(mode, kbps, w, h, fps):
    cmd = [sys.argv[1], '--synth', '--server', 'http://127.0.0.1:1', '--audio', 'off',
           '--voice', 'off', '--mode', mode, '--kbps', str(kbps), '--exit-on-stdin-eof']
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, text=True, encoding='utf8') as p:
        try:
            time.sleep(2)
            p.stdin.write('{"cmd":"stats"}\n'); p.stdin.flush()
            start = time.monotonic()
            time.sleep(3)
            p.stdin.write('{"cmd":"stats"}\n'); p.stdin.flush()
            elapsed = time.monotonic() - start
            time.sleep(0.3)
            output, _ = p.communicate(timeout=5)
            if p.returncode != 0:
                raise RuntimeError(f'{mode}: shutdown returned {p.returncode}')
        finally:
            if p.poll() is None:
                p.kill()
    a, b = [json.loads(line)['stats'] for line in output.splitlines() if line.startswith('{')]
    measured = (b['encoded'] - a['encoded']) / elapsed
    print(f"{mode}: {b['w']}x{b['h']}, {measured:.1f} encoded fps, {b['bitrate']} bps", flush=True)
    assert (b['w'], b['h'], b['targetFps'], b['bitrate']) == (w, h, fps, kbps * 1000)
    assert b['bytes'] > a['bytes'] and fps * 0.8 < measured < fps * 1.1


def shutdown():
    cmd = [sys.argv[1], '--synth', '--server', 'http://127.0.0.1:1', '--audio', 'off',
           '--voice', 'off', '--mode', '1080p60', '--kbps', '8000', '--exit-on-stdin-eof']
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as p:
        try:
            time.sleep(2)
            p.stdin.write(b'{"cmd":"stats"}\n'); p.stdin.flush()
            time.sleep(3)
            p.stdin.write(b'{"cmd":"stats"}\n'); p.stdin.flush()
            time.sleep(0.3)
            start = time.monotonic()
            p.stdin.close()
            if p.wait(timeout=5) != 0:
                raise RuntimeError(f'shutdown returned {p.returncode}')
            print(f'1080p60 DEVNULL: EOF in {time.monotonic() - start:.3f}s', flush=True)
        finally:
            if p.poll() is None:
                p.kill()


if sys.argv[2:] == ['--shutdown']:
    shutdown()
    sys.exit(0)

probe('720p30', 4000, 1280, 720, 30)
probe('1080p60', 8000, 1920, 1080, 60)
probe('1440p60', 15000, 2560, 1440, 60)
