#!/bin/bash -p
# Disposable, empty fixtures only. No user recovery directory is inspected.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
umask 077
[[ $(/usr/bin/uname -s) == Darwin && $EUID != 0 && $HOME == /Users/?* ]] || exit 1
preflight=$(/usr/bin/dirname "$0")/initialize-recovery-home-macos.sh
sandbox=$(/usr/bin/mktemp -d "$HOME/rustide-preflight.XXXXXXXX")
parent="$sandbox/Application Support"
root=$parent/Rustide-Recovery-v1
store=$root/workspace-0123456789abcdef0123456789abcdef
bank=$store/0a

cleanup() {
    [[ $sandbox == "$HOME"/rustide-preflight.???????? && ! -L $sandbox ]] || exit 1
    /bin/rm -rf "$sandbox"
}
trap cleanup EXIT

accept() {
    local result
    result=$(/bin/bash -p "$preflight" "$parent")
    [[ $result == "$root" ]] || exit 1
}

reject() {
    local result
    if result=$(/bin/bash -p "$preflight" "$1" 2>/dev/null) || [[ -n $result ]]; then
        printf '%s\n' 'An unsafe recovery layout passed verification or produced a path.' >&2
        exit 1
    fi
}

/bin/mkdir "$parent"
/bin/ln -s "$parent" "$sandbox/alias"
reject "$sandbox/alias"
reject "$parent/../Application Support"
reject "$parent/"
reject "relative"
/bin/chmod 720 "$parent"
reject "$parent"
/bin/chmod 700 "$parent"
/bin/chmod +a "everyone allow list,directory_inherit" "$parent"
reject "$parent"
[[ ! -e $root ]]
# Removing an ancestor's ACL leaves the inherited entry on its child.
/bin/mkdir "$root"
/bin/chmod -N "$parent"
reject "$parent"
/bin/rmdir "$root"

/bin/chmod +a "everyone deny delete" "$parent"
accept
/bin/chmod -N "$parent"
/bin/chmod 750 "$root"
reject "$parent"
[[ $(/usr/bin/find -P "$root" -prune -perm 750 -print) == "$root" ]]
/bin/chmod 700 "$root"
/bin/mkdir "$store"
for file in journal {0..3}{a,b} attempts outcomes plan-a plan-b; do
    : > "$store/$file"
done
accept
/bin/chmod 705 "$store"
reject "$parent"
/bin/chmod 700 "$store"
/bin/chmod 640 "$bank"
reject "$parent"
/bin/chmod 600 "$bank"
/bin/chmod +a "everyone allow read" "$bank"
reject "$parent"
/bin/chmod -N "$bank"
/bin/ln "$bank" "$sandbox/other-name"
reject "$parent"
/bin/rm "$sandbox/other-name"
/bin/rm "$bank"
/bin/ln -s "$store/1a" "$bank"
reject "$parent"
/bin/rm "$bank"
: > "$bank"
/bin/rm "$store/attempts" "$store/outcomes" "$store/plan-a" "$store/plan-b"
accept
for name in .hidden plan-c Plan-b Outcomes outcomes.bak $'attempts\n'; do
    : > "$store/$name"
    reject "$parent"
    /bin/rm "$store/$name"
done
/bin/mkdir "$root/unknown"
reject "$parent"
/bin/rmdir "$root/unknown"
accept
printf '%s\n' 'macOS recovery preflight passed for private stores and rejected unsafe paths, links, modes, ACLs and names.'
