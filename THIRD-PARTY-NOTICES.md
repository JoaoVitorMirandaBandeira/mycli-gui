# Avisos de terceiros

O my-gui é distribuído sob a GPL-3.0 (veja `LICENSE`). O editor SQL embutido em `my-gui/index.html` inclui os pacotes abaixo, todos sob a licença MIT, que é compatível com a GPL-3.0.

| Pacote | Versão | Copyright |
|---|---|---|
| @codemirror/autocomplete | 6.20.4 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @codemirror/commands | 6.11.2 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @codemirror/lang-sql | 6.10.0 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @codemirror/language | 6.13.1 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @codemirror/state | 6.7.6 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @codemirror/streamparser | 6.0.0 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @codemirror/view | 6.44.2 | Copyright (C) 2018-2021 by Marijn Haverbeke and others |
| @lezer/common | 1.5.7 | Copyright (C) 2018 by Marijn Haverbeke and others |
| @lezer/highlight | 1.2.5 | Copyright (C) 2018 by Marijn Haverbeke and others |
| @lezer/lr | 1.4.13 | Copyright (C) 2018 by Marijn Haverbeke and others |
| @marijn/find-cluster-break | 1.0.4 | Copyright (C) 2024 by Marijn Haverbeke  |
| crelt | 1.0.7 | Copyright (C) 2020 by Marijn Haverbeke  |
| style-mod | 4.1.5 | Copyright (C) 2018 by Marijn Haverbeke and others |
| w3c-keyname | 2.2.8 | Copyright (C) 2016 by Marijn Haverbeke and others |

Texto da licença MIT (idêntico em todos os pacotes acima, exceto pela linha de copyright):

```
Copyright (C) 2018-2021 by Marijn Haverbeke <marijn@haverbeke.berlin> and others

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

## Runtime do AppImage (type2-runtime 20251108)

O AppImage da v2 para Linux x86-64 embute o runtime oficial `AppImage/type2-runtime` na tag `20251108`, compilado estaticamente em Alpine Linux 3.21 com musl libc. O runtime e os componentes ligados a ele estão abaixo, conforme a `LICENSE`, o `Makefile` e os scripts de build dessa tag.

| Componente | Licença | Fonte |
|---|---|---|
| type2-runtime (`runtime.c` e patches) | MIT | https://github.com/AppImage/type2-runtime/blob/20251108/LICENSE |
| musl libc (Alpine 3.21) | MIT | https://git.musl-libc.org/cgit/musl/tree/COPYRIGHT |
| libfuse 3.15.0 (com o patch do type2-runtime em `patches/libfuse/mount.c.diff`) | LGPL-2.1 | https://github.com/libfuse/libfuse/blob/fuse-3.15.0/LICENSE |
| squashfuse 0.5.2 | BSD-2-Clause | https://github.com/vasi/squashfuse/blob/0.5.2/LICENSE |
| zstd (Alpine 3.21) | BSD-3-Clause | https://github.com/facebook/zstd/blob/dev/LICENSE |
| zlib (Alpine 3.21) | zlib | https://zlib.net/zlib_license.html |
| mimalloc (Alpine 3.21) | MIT | https://github.com/microsoft/mimalloc/blob/v2.1.7/LICENSE |

O `src/runtime/runtime.c` também inclui a implementação de MD5 do WjCryptLib, em domínio público.
