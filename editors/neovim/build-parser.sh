#!/bin/sh
# Builds the tree-sitter parser Neovim loads from parser/pklang.so.
set -e
here=$(cd "$(dirname "$0")" && pwd)
grammar="$here/../tree-sitter-pklang/src"
mkdir -p "$here/parser"
${CC:-cc} -shared -fPIC -O2 -I "$grammar" "$grammar/parser.c" -o "$here/parser/pklang.so"
echo "built $here/parser/pklang.so"
