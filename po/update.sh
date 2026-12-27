#!/bin/sh
# Saca los textos del código a ventanal.pot y pone al día cada idioma. Necesita gettext.
set -eu
cd "$(dirname "$0")/.."
xgettext --language=Rust --from-code=UTF-8 --keyword --keyword='tr!' --keyword='mark!' --keyword='trn!:1,2' \
    --package-name=ventanal --sort-by-file --add-location=file -o po/ventanal.pot \
    $(ls src/*.rs | grep -v i18n.rs)
for file in po/*.po; do
    msgmerge --quiet --update --backup=none --no-fuzzy-matching --add-location=file "$file" po/ventanal.pot
    printf '%s: ' "$file" && msgfmt --check --statistics -o /dev/null "$file"
done
