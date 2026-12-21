#!/bin/bash -p
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
[[ $(/usr/bin/uname -s) == Darwin && $EUID != 0 && $HOME == /Users/?* ]] || exit 1
umask 077
preflight=$(/usr/bin/dirname "$0")/assert-replacement-file-macos.sh
root=$(/usr/bin/mktemp -d "$HOME/rustide-replacement.XXXXXXXX")
file="$root/plain [a]"
cleanup() {
    /bin/rm -f "$root/alias" "$root/redirect" "$file"
    /bin/rmdir "$root"
}
trap cleanup EXIT
refuse() {
    if /bin/bash -p "$preflight" "$1" 2>/dev/null; then
        echo 'Replacement preflight should have refused this case.' >&2
        exit 1
    fi
}

printf 'original' > "$file"
/bin/bash -p "$preflight" "$file"
refuse relative
refuse "$root"
refuse "$root/missing"
/bin/ln "$file" "$root/alias"
refuse "$file"
/bin/rm "$root/alias"
/bin/ln -s "$root" "$root/redirect"
refuse "$root/redirect/plain [a]"
/bin/rm "$root/redirect"
/bin/bash -p "$preflight" "$file"

/usr/bin/xattr -w com.example.fixture extra "$file"
refuse "$file"
[[ $(/usr/bin/xattr -p com.example.fixture "$file") == extra ]]
/usr/bin/xattr -d com.example.fixture "$file"
/bin/chmod +a 'everyone allow read' "$file"
refuse "$file"
/bin/chmod -N "$file"
/bin/bash -p "$preflight" "$file"
/bin/chmod +a 'everyone deny add_file' "$root"
refuse "$file"
/bin/chmod -N "$root"
command chflags hidden "$file"
refuse "$file"
command chflags nohidden "$file"
/bin/bash -p "$preflight" "$file"
[[ $(/bin/cat "$file") == original ]]
echo 'macOS replacement eligibility passed.'
