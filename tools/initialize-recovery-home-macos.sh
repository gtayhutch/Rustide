#!/bin/bash -p
# Trusted host preflight. Invoke with /bin/bash -p before starting the worker.
# The optional existing parent is a host choice, never a workspace setting.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
umask 077

refuse() {
    printf '%s\n' 'Cannot verify private recovery storage. Check its location, permissions and layout.' >&2
    exit 1
}

[[ $(/usr/bin/uname -s) == Darwin && $UID == "$EUID" && $EUID != 0 && $# -le 1 ]] || refuse
parent=${1-"$HOME/Library/Application Support"}
[[ $HOME == /Users/?* && ${HOME#/Users/} != */* ]] || refuse
[[ $parent == "$HOME" || $parent == "$HOME/"* ]] || refuse
case "$parent/" in
    *[[:cntrl:]]*|*//*|*/./*|*/../*) refuse ;;
esac

# Evaluate only the named entry. Never follow links or descend into a
# directory until its owner and permissions have been checked.
require_entry() {
    local path=$1 match
    shift
    match=$(/usr/bin/find -P "$path" -prune "$@" -print 2>/dev/null) || refuse
    [[ $match == "$path" ]] || refuse
}

require_ancestor() {
    local path=$1 owner=$2 listing acl
    local deny_delete='^[[:blank:]]*0: group:everyone deny delete$'
    require_entry "$path" -type d -uid "$owner" ! -perm -020 ! -perm -002
    # macOS protects standard home directories against accidental deletion.
    # Only that non-inheriting deny rule may appear on an ancestor.
    listing=$(/bin/ls -lde "$path" 2>/dev/null) || refuse
    if [[ $listing == *$'\n'* ]]; then
        acl=${listing#*$'\n'}
        [[ $acl =~ $deny_delete ]] || refuse
    fi
}

require_ancestor / 0
require_ancestor /Users 0
require_entry /Users -fstype local -fstype apfs ! -fstype rdonly
volume=$(/usr/bin/stat -f %d /Users 2>/dev/null) || refuse
require_same_volume() {
    local device
    device=$(/usr/bin/stat -f %d "$1" 2>/dev/null) || refuse
    [[ $device == "$volume" ]] || refuse
}

cursor=/Users
remaining=${parent#/Users/}/
while [[ -n $remaining ]]; do
    cursor=$cursor/${remaining%%/*}
    remaining=${remaining#*/}
    require_ancestor "$cursor" "$EUID"
    require_same_volume "$cursor"
done

root=$parent/Rustide-Recovery-v1
if [[ ! -e $root && ! -L $root ]]; then
    /bin/mkdir -m 700 "$root" 2>/dev/null || refuse
fi
require_private() {
    require_entry "$@" -uid "$EUID" ! -acl
    require_same_volume "$1"
}

# NUL-delimited, one level at a time, including hidden entries. A failed
# enumeration or a rejected entry must fail the entire pipeline.
children() {
    /usr/bin/find -P "$1" -mindepth 1 -maxdepth 1 -print0 2>/dev/null
}

require_private "$root" -type d -perm 700
stores=0
children "$root" | while IFS= read -r -d '' store; do
    stores=$((stores + 1))
    [[ $stores -le 256 && ${store##*/} =~ ^workspace-[0-9a-f]{32}$ ]] || refuse
    require_private "$store" -type d -perm 700
    files=0
    children "$store" | while IFS= read -r -d '' file; do
        files=$((files + 1))
        [[ $files -le 13 ]] || refuse
        case ${file##*/} in
            journal|[0-3][ab]|attempts|outcomes|plan-[ab]) ;;
            *) refuse ;;
        esac
        require_private "$file" -type f -links 1 -perm 600
    done || exit 1
done || exit 1
printf '%s\n' "$root"
