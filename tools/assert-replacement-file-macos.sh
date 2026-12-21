#!/bin/bash -p
# Explicit host check for one ordinary file in a trusted, stable directory.
# Keep Rust's identity, byte, owner, group and mode checks at publication.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
refuse() {
    echo 'Replacement requires a plain local file without extended metadata.' >&2
    exit 1
}

[[ $# == 1 && $(/usr/bin/uname -s) == Darwin && $UID == "$EUID" && $EUID != 0 ]] || refuse
path=$1
case "$path/" in
    *//*|*/./*|*/../*|*[[:cntrl:]]*) refuse ;;
    /*) ;;
    *) refuse ;;
esac

# Reject redirects before querying the target or any of its descendants.
part=
IFS=/ read -r -a components <<< "$path"
for name in "${components[@]}"; do
    [[ -n $name ]] || continue
    part=$part/$name
    [[ ! -L $part ]] || refuse
done
[[ -f $path && -r $path && -w $path ]] || refuse
parent=${path%/*}
[[ -n $parent ]] || refuse
directory=$(/usr/bin/find -P "$parent" -prune -type d ! -acl -print 2>/dev/null) || refuse
[[ $directory == "$parent" ]] || refuse
ordinary=$(/usr/bin/find -P "$path" -prune -type f -links 1 -uid "$EUID" \
    -fstype local -fstype apfs ! -fstype rdonly ! -acl ! -xattr -print 2>/dev/null) || refuse
[[ $ordinary == "$path" ]] || refuse
flags=$(/usr/bin/stat -f '%f' "$path" 2>/dev/null) || refuse
[[ $flags == 0 ]] || refuse
# Also require successful enumeration. Count bytes to include newline-only names.
bytes=$(/usr/bin/xattr "$path" 2>/dev/null | /usr/bin/wc -c) || refuse
[[ $bytes -eq 0 ]] || refuse
