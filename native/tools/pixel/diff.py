"""Diff de pixels no estilo pixelmatch, sem dependência nova.

Uso: python diff.py <ref.png> <alvo.png> [--out diff.png] [--threshold 0.1] [--aa 1] [--limit 2.0]
- Métrica: delta de cor YIQ do pixelmatch (0..1); pixel difere se delta > threshold.
- --aa N: tolera deslocamento de até N px (pixel só conta se nenhum vizinho do outro lado bate).
  ponytail: substitui a detecção de antialias do pixelmatch; trocar por `pixelmatch` (npm) se precisar paridade exata.
- Sai com código 1 se % > --limit (serve como gate de CI).
"""
import argparse, sys
import numpy as np
from PIL import Image

MAX_DELTA = 35215.0  # máximo do delta YIQ quadrático (constante do pixelmatch)

def yiq(rgb):
    r, g, b = rgb[..., 0], rgb[..., 1], rgb[..., 2]
    return np.stack([r * .29889531 + g * .58662247 + b * .11448223,
                     r * .59597799 - g * .27417610 - b * .32180189,
                     r * .21147017 - g * .52261711 + b * .31114694], -1)

def delta(a, b):
    d = yiq(a) - yiq(b)
    return (.5053 * d[..., 0] ** 2 + .299 * d[..., 1] ** 2 + .1957 * d[..., 2] ** 2) / MAX_DELTA

def diff_mask(a, b, threshold=.1, aa=0):
    t = threshold ** 2  # pixelmatch compara delta com threshold^2
    bad = delta(a, b) > t
    if aa:
        h, w = bad.shape
        pa = np.pad(a, ((aa, aa), (aa, aa), (0, 0)), mode='edge')
        pb = np.pad(b, ((aa, aa), (aa, aa), (0, 0)), mode='edge')
        ok_ab = np.zeros_like(bad); ok_ba = np.zeros_like(bad)
        for dy in range(-aa, aa + 1):
            for dx in range(-aa, aa + 1):
                sb = pb[aa + dy:aa + dy + h, aa + dx:aa + dx + w]
                sa = pa[aa + dy:aa + dy + h, aa + dx:aa + dx + w]
                ok_ab |= delta(a, sb) <= t
                ok_ba |= delta(b, sa) <= t
        bad &= ~(ok_ab & ok_ba)
    return bad

def main():
    p = argparse.ArgumentParser()
    p.add_argument('ref'); p.add_argument('alvo')
    p.add_argument('--out', default='diff.png')
    p.add_argument('--threshold', type=float, default=.1)
    p.add_argument('--aa', type=int, default=0)
    p.add_argument('--limit', type=float, default=None)
    o = p.parse_args()
    a = np.asarray(Image.open(o.ref).convert('RGB'), dtype=np.float64)
    b = np.asarray(Image.open(o.alvo).convert('RGB'), dtype=np.float64)
    if a.shape != b.shape:
        sys.exit(f'tamanhos diferentes: {a.shape} vs {b.shape}')
    bad = diff_mask(a, b, o.threshold, o.aa)
    pct = 100 * bad.mean()
    # Imagem de diff igual ao pixelmatch: referência em cinza claro, pixels diferentes em vermelho.
    gray = (255 - .1 * (255 - yiq(a)[..., 0])).clip(0, 255)
    img = np.repeat(gray[..., None], 3, -1); img[bad] = (255, 0, 0)
    Image.fromarray(img.astype(np.uint8)).save(o.out)
    print(f'{pct:.2f}% diferentes ({int(bad.sum())}/{bad.size}) threshold={o.threshold} aa={o.aa} -> {o.out}')
    if o.limit is not None and pct > o.limit:
        print(f'REPROVOU: {pct:.2f}% > limite {o.limit}%'); sys.exit(1)

if __name__ == '__main__':
    # Autoteste: imagem igual dá 0%; deslocar 1 px some com --aa 1.
    if sys.argv[1:] == ['--selftest']:
        x = np.zeros((20, 20, 3)); x[5:15, 5:15] = 255
        assert not diff_mask(x, x).any()
        y = np.roll(x, 1, 1)
        assert diff_mask(x, y).sum() == 20 and not diff_mask(x, y, aa=1).any()
        print('selftest ok'); sys.exit(0)
    main()
