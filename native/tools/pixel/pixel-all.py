"""Roda todos os pares tela/estado: web (capture-web.mjs) contra o app (native.exe --render-screen).

Uso: python pixel-all.py [--exe native/target/release/native.exe] [--web S:/Projetos/stream-p2p/web] [--out pasta]
Limites (ticket 02): tela inteira ≤2%, cada componente (recorte [data-cell]) ≤5%, recorte de texto (TEXT) ≤8%; threshold 0.1, --aa 1.
Sai com 1 se algum par passar do limite. Telas vêm de `native.exe --render-screen list`.
"""
import argparse, json, pathlib, subprocess, sys
import numpy as np
from PIL import Image
from diff import diff_mask

HERE = pathlib.Path(__file__).resolve().parent
p = argparse.ArgumentParser()
p.add_argument('--exe', default=str(HERE.parents[1] / 'target' / 'release' / 'native.exe'))
p.add_argument('--web', default=str(HERE.parents[2] / 'web'))
p.add_argument('--out', default=str(HERE.parents[1] / 'target' / 'pixel'))
p.add_argument('--screen-limit', type=float, default=2.0)
p.add_argument('--cell-limit', type=float, default=5.0)
# Ticket 18: recortes só de texto (antialias/hinting de fonte pequena) têm teto 8%.
p.add_argument('--text-limit', type=float, default=8.0)
TEXT = ('kicker', 'display', 'ov-', 'atalho')
o = p.parse_args()
out = pathlib.Path(o.out); out.mkdir(parents=True, exist_ok=True)
load = lambda f: np.asarray(Image.open(f).convert('RGB'), dtype=np.float64)

listed = subprocess.run([o.exe, '--render-screen', 'list'], capture_output=True, text=True, check=True).stdout.split('\n')
fail = 0
for line in filter(None, (l.strip() for l in listed)):
    screen, *states = line.split()
    for st in states:
        web, app = out / f'{screen}-{st}-web.png', out / f'{screen}-{st}-app.png'
        subprocess.run(['node', str(HERE / 'capture-web.mjs'), screen, st, str(web), f'--web={o.web}'], check=True)
        subprocess.run([o.exe, '--render-screen', screen, st, str(app)], check=True)
        a, b = load(web), load(app)
        bad = diff_mask(a, b, .1, 1)
        img = np.repeat((255 - .1 * (255 - a.mean(-1)))[..., None], 3, -1); img[bad] = (255, 0, 0)
        Image.fromarray(img.astype(np.uint8)).save(out / f'{screen}-{st}-diff.png')
        pct = 100 * bad.mean(); ok = pct <= o.screen_limit; fail += not ok
        print(f'{"ok " if ok else "REPROVOU"} {screen}/{st}: {pct:.2f}% (limite {o.screen_limit}%)')
        cells = web.with_name(web.name + '.cells.json')
        for c in json.loads(cells.read_text()) if cells.exists() else []:
            y0, x0 = max(c['y'], 0), max(c['x'], 0)
            m = bad[y0:c['y'] + c['h'], x0:c['x'] + c['w']]
            lim = o.text_limit if c['name'].startswith(TEXT) else o.cell_limit
            cp = 100 * m.mean(); cok = cp <= lim; fail += not cok
            print(f'   {"ok " if cok else "REPROVOU"} {c["name"]:<14} {cp:5.2f}%')
sys.exit(1 if fail else 0)
