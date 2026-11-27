#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# fonts.sh: make tools/crystalx/fonts/*.ttf, the faces crystalX embeds for
# the core X fonts it serves: DejaVu Sans, Sans Mono and Serif, each
# regular, bold, slanted and bold slanted, cut to the same characters as
# tools/subset-fonts.sh (Latin-1 and Extended-A, Greek, Cyrillic,
# punctuation, arrows, maths, shapes, symbols) plus box drawing and
# blocks, and what the Adobe Symbol font has (mathematical operators,
# letterlike symbols, double arrows, bracket pieces), for every face. From the same DejaVu release, without hinting.
# Needs curl and python3 (fontTools goes in a temporary venv).
set -euo pipefail
cd "$(dirname "$0")"
VER=2.37
SHA=fa9ca4d13871dd122f61258a80d01751d603b4d3ee14095d65453b4e846e17d7   # as Buildroot's dejavu.hash
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
curl -sSfL -o "$W/dejavu.tar.bz2" \
  "https://github.com/dejavu-fonts/dejavu-fonts/releases/download/version_${VER//./_}/dejavu-fonts-ttf-$VER.tar.bz2"
echo "$SHA  $W/dejavu.tar.bz2" | (sha256sum -c - 2>/dev/null || shasum -a 256 -c -) >/dev/null
tar -C "$W" -xjf "$W/dejavu.tar.bz2"
python3 -m venv "$W/venv"
"$W/venv/bin/pip" -q install fonttools==4.60.2
U=U+0020-007E,U+00A0-017F,U+0192,U+02C6-02DC,U+0391-03C9,U+0401-045F,U+2010-2027,U+2030-203A
U=$U,U+2044,U+20AC,U+2116,U+2122,U+2190-2199,U+21B5,U+2212,U+2219,U+221A,U+221E,U+2248
U=$U,U+2260-2265,U+2302,U+2318,U+2325,U+2387,U+23CE,U+23CF,U+25A0-25FF,U+2600-2613
U=$U,U+2639-263C,U+2660-266F,U+2713-2718,U+FFFD,U+2500-259F
U=$U,U+03D1,U+03D2,U+03D5,U+03D6,U+2111,U+2118,U+211C,U+2135,U+21D0-21D5,U+2200-22FF
U=$U,U+2320,U+2321,U+2329,U+232A,U+239B-23AF,U+27E8,U+27E9
mkdir -p fonts
for f in DejaVuSans DejaVuSans-Bold DejaVuSans-Oblique DejaVuSans-BoldOblique \
         DejaVuSansMono DejaVuSansMono-Bold DejaVuSansMono-Oblique DejaVuSansMono-BoldOblique \
         DejaVuSerif DejaVuSerif-Bold DejaVuSerif-Italic DejaVuSerif-BoldItalic; do
  "$W/venv/bin/pyftsubset" "$W/dejavu-fonts-ttf-$VER/ttf/$f.ttf" --unicodes="$U" --no-hinting \
    --layout-features='' --drop-tables+=GSUB,GPOS,GDEF,kern,FFTM,DSIG,MATH \
    --name-IDs=0,1,2,4,6,13,14 --output-file="fonts/$f.ttf"
done
cp "$W/dejavu-fonts-ttf-$VER/LICENSE" fonts/LICENSE
ls -l fonts
