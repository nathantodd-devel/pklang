#!/bin/sh
# Builds pklang from this source tree and installs the tools and the standard
# library, on Linux and macOS. See `./install.sh --help`.
set -eu

usage() {
    cat <<'USAGE'
Builds pklang from source and installs it with its standard library.

Usage: ./install.sh [options]

Options:
  --prefix DIR   Install into DIR/bin and DIR/lib/pklang/std
                 (default: $PREFIX, or ~/.local)
  --no-llvm      Don't build against LLVM; the tools will run clang instead
  --uninstall    Remove what this script installed into the prefix
  -h, --help     Show this help

Environment:
  PREFIX               Default for --prefix
  DESTDIR              Prepended to every installed path, for packaging
  LLVM_SYS_211_PREFIX  Where LLVM 21 is, if it isn't found automatically
  CC                   The C compiler used for linking (default: cc)
USAGE
}

say() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

prefix=${PREFIX:-}
llvm=true
uninstall=false
while [ $# -gt 0 ]; do
    case $1 in
        --prefix) [ $# -ge 2 ] || die "--prefix needs a directory"; prefix=$2; shift ;;
        --prefix=*) prefix=${1#--prefix=} ;;
        --no-llvm) llvm=false ;;
        --uninstall) uninstall=true ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown option '$1' (see --help)" ;;
    esac
    shift
done
[ -n "$prefix" ] || prefix=${HOME:?HOME is not set; pass --prefix}/.local
case $prefix in
    /*) ;;
    *) prefix=$PWD/$prefix ;;
esac

os=$(uname -s)
case $os in
    Linux | Darwin) ;;
    *) die "unsupported system '$os': this script is for Linux and macOS" ;;
esac

source=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=${DESTDIR:-}$prefix
manifest=lib/pklang/install-manifest

# Use sudo for copying if the closest directory that exists isn't writable.
# The build itself never runs under sudo.
existing=$root
while [ ! -e "$existing" ]; do existing=$(dirname -- "$existing"); done
sudo=
if [ ! -w "$existing" ] || { [ -d "$root/bin" ] && [ ! -w "$root/bin" ]; } ||
    { [ -d "$root/lib" ] && [ ! -w "$root/lib" ]; }; then
    have sudo || die "$root is not writable; choose another --prefix"
    sudo=sudo
fi

# Removes the files an earlier install recorded, and nothing else.
remove_installed() {
    while IFS= read -r file; do
        case $file in
            */../*) ;;
            bin/pk* | lib/pklang/std/*) $sudo rm -f -- "$root/$file" ;;
        esac
    done <"$root/$manifest"
    $sudo rm -f -- "$root/$manifest"
}

if $uninstall; then
    [ -f "$root/$manifest" ] || die "no pklang installed by this script in $root"
    remove_installed
    if [ -d "$root/lib/pklang/std" ]; then
        # Deepest first; directories holding other files are left alone
        find "$root/lib/pklang/std" -depth -type d -exec $sudo rmdir {} \; 2>/dev/null || true
    fi
    $sudo rmdir "$root/lib/pklang" 2>/dev/null || true
    say "Removed pklang from $root"
    exit 0
fi

# --- Check what the build needs ---

[ -f "$source/Cargo.toml" ] && [ -d "$source/std" ] ||
    die "$source is not a pklang source tree"

# rustup's default location, for shells that haven't loaded its environment
if ! have cargo && [ -x "${CARGO_HOME:-${HOME:-}/.cargo}/bin/cargo" ]; then
    PATH=${CARGO_HOME:-${HOME:-}/.cargo}/bin:$PATH
fi
have cargo || die "cargo was not found; install Rust from https://rustup.rs"

if ! have "${CC:-cc}"; then
    if [ "$os" = Darwin ]; then
        die "no C compiler found; run: xcode-select --install"
    fi
    die "no C compiler found; install gcc or clang"
fi

# Whether $1 is the llvm-config of an LLVM 21.
is_llvm_21() {
    case $("$1" --version 2>/dev/null) in
        21.*) return 0 ;;
        *) return 1 ;;
    esac
}

# Sets llvm_prefix to a directory whose bin holds an LLVM 21 llvm-config.
# llvm-sys would also accept newer versions, so it's told exactly which to use.
find_llvm() {
    for candidate in "$@"; do
        is_llvm_21 "$candidate" || continue
        llvm_prefix=$("$candidate" --prefix)
        for name in llvm-config-21 llvm-config21 llvm21-config llvm-config; do
            if is_llvm_21 "$llvm_prefix/bin/$name"; then return 0; fi
        done
    done
    return 1
}

llvm_help() {
    say "error: LLVM 21's development files were not found. Install them with:"
    if [ "$os" = Darwin ]; then
        say "  brew install llvm@21"
    else
        say "  Fedora:         sudo dnf install llvm-devel   (llvm21-devel if that isn't 21)"
        say "  Debian, Ubuntu: llvm-21-dev and libpolly-21-dev, from https://apt.llvm.org"
        say "  Arch:           sudo pacman -S llvm           (llvm21 if that isn't 21)"
    fi
    say "or set LLVM_SYS_211_PREFIX to where LLVM 21 is, or pass --no-llvm to use clang."
}

if $llvm; then
    if [ -n "${LLVM_SYS_211_PREFIX:-}" ]; then
        llvm_prefix=$LLVM_SYS_211_PREFIX
        found=false
        for name in llvm-config-21 llvm-config21 llvm21-config llvm-config; do
            if is_llvm_21 "$llvm_prefix/bin/$name"; then found=true; fi
        done
        $found || die "LLVM_SYS_211_PREFIX=$llvm_prefix has no LLVM 21 llvm-config in its bin"
    else
        brew_llvm=
        if have brew; then brew_llvm=$(brew --prefix llvm@21 2>/dev/null) || brew_llvm=; fi
        find_llvm llvm-config-21 llvm-config21 llvm21-config llvm-config \
            ${brew_llvm:+"$brew_llvm/bin/llvm-config"} \
            /opt/homebrew/opt/llvm@21/bin/llvm-config \
            /opt/homebrew/opt/llvm/bin/llvm-config \
            /usr/local/opt/llvm@21/bin/llvm-config \
            /usr/local/opt/llvm/bin/llvm-config \
            /usr/lib/llvm-21/bin/llvm-config \
            /usr/lib/llvm21/bin/llvm-config \
            /usr/lib64/llvm21/bin/llvm-config || { llvm_help >&2; exit 1; }
    fi
    LLVM_SYS_211_PREFIX=$llvm_prefix
    export LLVM_SYS_211_PREFIX
    say "Using LLVM 21 from $llvm_prefix"
else
    have clang || die "--no-llvm needs clang, which was not found"
fi

# --- Build ---

stage=$(mktemp -d "${TMPDIR:-/tmp}/pklang-install.XXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM

say "Building pklang..."
set -- --path "$source" --root "$stage" --locked --no-track --force \
    --bins --target-dir "$source/target"
$llvm || set -- "$@" --no-default-features
# cargo would warn that the staging directory isn't on the PATH
PATH=$PATH:$stage/bin cargo install "$@"

# --- Install ---

(
    cd "$stage"
    find bin -type f
    cd "$source"
    find std -type f -name '*.pk' | sed 's|^|lib/pklang/|'
) >"$stage/manifest"

say "Installing into $root..."
[ ! -f "$root/$manifest" ] || remove_installed
while IFS= read -r file; do
    case $file in
        bin/*) from=$stage/$file mode=755 ;;
        *) from=$source/${file#lib/pklang/} mode=644 ;;
    esac
    $sudo mkdir -p "$(dirname -- "$root/$file")"
    # Copied beside the target and renamed, so a running tool isn't overwritten
    $sudo cp "$from" "$root/$file.new"
    $sudo chmod "$mode" "$root/$file.new"
    $sudo mv -f "$root/$file.new" "$root/$file"
done <"$stage/manifest"
$sudo cp "$stage/manifest" "$root/$manifest"
$sudo chmod 644 "$root/$manifest"

# --- Check that it works ---

cat >"$stage/check.pk" <<'PK'
import std::io::printf;

fn main() -> s32 {
    printf("ok\n");
    0
}
PK
result=$(PKLANG_STD="$root/lib/pklang/std" "$root/bin/pkrun" "$stage/check.pk") ||
    die "installed, but compiling a test program failed (see above)"
[ "$result" = ok ] || die "installed, but a test program printed '$result' instead of 'ok'"

say "Installed pklang:"
say "  tools             $prefix/bin"
say "  standard library  $prefix/lib/pklang/std"

if [ -n "${PKLANG_STD:-}" ]; then
    warn "PKLANG_STD is set, so $PKLANG_STD is used instead of the installed library"
fi
if [ -z "${DESTDIR:-}" ]; then
    case :$PATH: in
        *:"$prefix/bin":*)
            found=$(command -v pkcc || true)
            if [ "$found" != "$prefix/bin/pkcc" ]; then
                warn "$found comes first on your PATH and hides $prefix/bin/pkcc"
            fi
            ;;
        *)
            say
            say "Add the tools to your PATH, in your shell's startup file:"
            say "  export PATH=\"$prefix/bin:\$PATH\""
            ;;
    esac
fi
