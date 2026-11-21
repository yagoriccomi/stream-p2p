"""Gera os TTF estáticos de native/ui/fonts a partir das fontes variáveis do Google Fonts.

Slint 1.18 não tem font-stretch nem eixos variáveis: cada largura/peso usado pela web vira um TTF
fixo com nome de família próprio. Uso: python fonts.py <pasta com Archivo.ttf Inter.ttf JetBrainsMono.ttf>
(baixe de https://github.com/google/fonts/tree/main/ofl/{archivo,inter,jetbrainsmono}).
"""
import sys, pathlib
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
from fontTools import subset

SRC = pathlib.Path(sys.argv[1])
OUT = pathlib.Path(__file__).resolve().parents[2] / 'ui' / 'fonts'
# (arquivo fonte, família no Slint, eixos, saída). Larguras de styles.css: 70 (.display, dlg h2), 75 (h1-h3, .brand), 90 (.kicker).
JOBS = [('Inter.ttf', 'Inter', {'wght': w, 'opsz': 14}, f'inter-{w}.ttf') for w in (400, 500, 600, 700)]
JOBS += [('JetBrainsMono.ttf', 'JetBrains Mono', {'wght': w}, f'jetbrains-mono-{w}.ttf') for w in (400, 500)]
JOBS += [('Archivo.ttf', 'Archivo 70', {'wdth': 70, 'wght': 900}, 'archivo-70-900.ttf')]
JOBS += [('Archivo.ttf', 'Archivo 75', {'wdth': 75, 'wght': w}, f'archivo-75-{w}.ttf') for w in (700, 800, 900)]
JOBS += [('Archivo.ttf', 'Archivo 90', {'wdth': 90, 'wght': 800}, 'archivo-90-800.ttf')]
# Latin + Latin-1 + pontuação geral + setas/símbolos usados nos textos.
UNI = list(range(0x20, 0x7F)) + list(range(0xA0, 0x180)) + list(range(0x2000, 0x2070)) + [0x20AC, 0x2122, 0x2190, 0x2192, 0x25CF, 0x2713, 0x2715, 0x22EF]
STYLE = {400: 'Regular', 500: 'Medium', 600: 'SemiBold', 700: 'Bold', 800: 'ExtraBold', 900: 'Black'}

for src, fam, axes, out in JOBS:
    f = instantiateVariableFont(TTFont(SRC / src), axes)
    w = axes['wght']
    o = subset.Options(); o.layout_features = ['*']; o.name_IDs = ['*']; o.notdef_outline = True
    s = subset.Subsetter(o); s.populate(unicodes=UNI); s.subset(f)
    name = f['name']
    for rec in list(name.names):
        if rec.nameID in (1, 2, 4, 6, 16, 17, 25):
            name.removeNames(nameID=rec.nameID)
    style = STYLE[w]
    for nid, val in ((1, fam), (2, 'Regular'), (4, f'{fam} {style}'), (6, f'{fam}-{style}'.replace(' ', '')), (16, fam), (17, style)):
        name.setName(val, nid, 3, 1, 0x409)
    f['OS/2'].usWeightClass = w
    f.save(OUT / out)
    print(out, (OUT / out).stat().st_size)
