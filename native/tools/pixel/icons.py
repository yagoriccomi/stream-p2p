"""Extrai os <symbol> de web/index.html para native/ui/icons/*.svg e gera native/ui/icons.slint.

Traço em branco: o Slint pinta com `colorize` (equivale ao currentColor da web). O logo mantém as cores.
Uso: python icons.py [caminho do web/index.html]  (padrão: ../../../web/index.html)
"""
import re, sys, pathlib
HERE = pathlib.Path(__file__).resolve().parent
UI = HERE.parents[1] / 'ui'
src = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else HERE.parents[2] / 'web' / 'index.html').read_text(encoding='utf-8')
(UI / 'icons').mkdir(exist_ok=True)
props = []
for sid, vb, body in re.findall(r'<symbol id="([^"]+)" viewBox="([^"]+)">(.*?)</symbol>', src, re.S):
    name = sid.removeprefix('i-')
    style = '' if sid == 'logo' else ' fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"'
    (UI / 'icons' / f'{name}.svg').write_text(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb}"{style}>{body}</svg>\n', encoding='utf-8')
    props.append(f'    out property <image> {name}: @image-url("icons/{name}.svg");')
(UI / 'icons.slint').write_text('// Gerado por native/tools/pixel/icons.py a partir dos <symbol> de web/index.html. Não editar à mão.\n'
                                'export global Icons {\n' + '\n'.join(props) + '\n}\n', encoding='utf-8')
print(len(props), 'ícones')
