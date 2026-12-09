#!/usr/bin/env bash
# Arma la carpeta portable y el zip a partir de un binario ya compilado.
#
#   packaging/empaquetar.sh <binario> <libreria-pdfium> <nombre-del-zip-sin-extension> [tessdata-dir]
#
# Si no se da tessdata-dir, descarga spa y eng de tessdata_best.
set -euo pipefail

BIN="$1"; PDFIUM="$2"; NAME="$3"; TESSDATA="${4:-}"
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${OUT_DIR:-$PWD/dist}"
STAGE="$OUT/$NAME"

rm -rf "$STAGE" "$OUT/$NAME.zip"
mkdir -p "$STAGE/data/tessdata" "$STAGE/data/models"
cp "$BIN" "$STAGE/"
cp "$PDFIUM" "$STAGE/"
cp "$HERE/LEEME.txt" "$STAGE/"
# EXTRA_FILES: archivos adicionales (p. ej. las DLL del runtime de Visual C++), separados por espacios.
for f in ${EXTRA_FILES:-}; do cp "$f" "$STAGE/"; done

for lang in spa eng; do
  if [ -n "$TESSDATA" ] && [ -f "$TESSDATA/$lang.traineddata" ]; then
    cp "$TESSDATA/$lang.traineddata" "$STAGE/data/tessdata/"
  else
    curl -fsSL --retry 4 -o "$STAGE/data/tessdata/$lang.traineddata" \
      "https://github.com/tesseract-ocr/tessdata_best/raw/main/$lang.traineddata"
  fi
done

(cd "$OUT" && if command -v zip >/dev/null; then zip -qr9 "$NAME.zip" "$NAME"; \
  else python3 -c "import shutil,sys; shutil.make_archive(sys.argv[1],'zip','.',sys.argv[1])" "$NAME"; fi)
echo "$OUT/$NAME.zip"
