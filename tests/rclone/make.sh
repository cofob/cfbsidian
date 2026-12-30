#!/bin/sh
# Makes the files for the tests of src/crypt.rs with rclone.
set -eu
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/plain" "$work/crypt"
export RCLONE_CONFIG=/dev/null RCLONE_CONFIG_C_TYPE=crypt RCLONE_CONFIG_C_REMOTE="$work/crypt" \
  RCLONE_CONFIG_C_FILENAME_ENCODING=base64
RCLONE_CONFIG_C_PASSWORD=$(rclone obscure 'correct horse / пароль')
export RCLONE_CONFIG_C_PASSWORD

: > "$work/plain/empty.bin"
printf 'Привет\n' > "$work/plain/small.bin"
yes 0123456789abcdef | tr -d '\n' | head -c 65537 > "$work/plain/large.bin"
rclone copy "$work/plain" c:
for name in empty small large; do
  cp "$work/crypt/$(rclone cryptdecode --reverse c: "$name.bin" | cut -f2 | tr -d ' ')" "$name.bin"
done

: > names.tsv
for path in a.md 'Папка/Заметка с пробелом.md' 'exactly 16 bytes' 'a/b/c/d.png' '.obsidian/app.json' \
  'Длинное имя заметки — с тире и цифрами 12345 для проверки.md'; do
  key=$(rclone cryptdecode --reverse c: "$path" | cut -f2 | tr -d ' ')
  printf '%s\t%s\n' "$path" "$key" >> names.tsv
done
