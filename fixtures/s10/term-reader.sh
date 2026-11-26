#!/bin/sh
# S10 terminal fixture: the tty in raw mode with bracketed paste on (as zsh and
# fish enable it), every byte the terminal sends appended to "$1".
out="$1"
printf 'Parliq S10 terminal fixture: raw bytes go to %s\n' "$out"
stty raw -echo
printf '\033[?2004h'
exec cat >> "$out"
