# LiteOCR

Aplicación de escritorio portable para Windows para hacer OCR a PDF e imágenes con
[LiteParse](https://github.com/run-llama/liteparse) y guardar el resultado como:

- **PDF con texto buscable**: el PDF original (o la imagen convertida en PDF) con el texto
  reconocido como capa invisible, para buscar, seleccionar y copiar.
- **Word con diseño** (`_diseño.docx`): reproduce la página tal cual y sigue siendo editable:
  columnas, márgenes, tamaños y tipos de letra, negrita, colores, sangrías, interlineado,
  tablas con celdas combinadas y bordes, logotipos, sellos y firmas como imágenes en su sitio,
  y encabezado y pie de página con el número de página automático. Funciona con PDF nativos
  y escaneados (mejor con OCRia-nano).
- **Word** sencillo (`.docx`): títulos, párrafos, listas y tablas, sin maquetación.
- **Excel** (`.xlsx`): una hoja con todo el contenido y una hoja por tabla, con los números como
  números.
- Markdown y texto plano.

Motores de OCR:

- **OCRia-nano-1**, los modelos propios de LiteParse (detector de líneas, reconocedores y
  LayoutNet para tablas) sobre ONNX Runtime. Se descargan desde la app (unos 70 MB).
- **Tesseract**, compilado dentro del programa, con los idiomas **español** e **inglés**
  (`tessdata_best`), que el zip ya incluye y la app vuelve a descargar si faltan.

Todo lo descargado se guarda en `data/` junto al ejecutable, así que la carpeta se puede mover o
copiar a un USB. Si esa carpeta no se puede escribir, se usa la carpeta de datos del usuario.

![LiteOCR](docs/captura.png)

## Descargar

Cada push que toca `tools/liteocr/` ejecuta el workflow **LiteOCR**
(`.github/workflows/liteocr.yml`) en Windows: compila, pasa los tests, hace una prueba de OCR
real y deja `LiteOCR-windows-x64.zip` como artefacto. También se puede lanzar a mano desde la
pestaña *Actions*.

Contenido del zip:

```
LiteOCR-windows-x64/
├── liteocr.exe          la aplicación (Tesseract y LiteParse van dentro)
├── pdfium.dll           motor de PDF
├── vcruntime140*.dll, msvcp140.dll   runtime de Visual C++ (solo Windows)
├── LEEME.txt
└── data/
    ├── tessdata/        spa.traineddata, eng.traineddata
    └── models/          aquí se instala OCRia-nano al pulsar «Descargar modelos»
```

## Compilar

En Windows: Rust 1.97 (toolchain MSVC), Visual Studio Build Tools con C++, CMake y Ninja
(Tesseract y Leptonica se compilan desde su código fuente la primera vez, unos minutos). El código
también compila en Linux y macOS, útil para desarrollar.

```bash
cd tools/liteocr
cargo build --release
```

LiteParse descarga PDFium al compilar. Sin acceso a GitHub durante la compilación se pueden dar
rutas locales con `PDFIUM_LIB_PATH` / `PDFIUM_INCLUDE_PATH` y
`TESSERACT_RS_LEPTONICA_SRC` / `TESSERACT_RS_TESSERACT_SRC`.

Empaquetar (copia el binario, la biblioteca de PDFium, los idiomas y `LEEME.txt` y hace el zip):

```bash
packaging/empaquetar.sh target/release/liteocr.exe /ruta/a/pdfium.dll LiteOCR-windows-x64
```

## Línea de comandos

```bash
liteocr.exe --cli [--descargar] [--ocria | --tesseract] [--formatos pdf,diseno,docx,xlsx,md,txt] [--salida DIR] archivos...
```

## Código

| Archivo | Qué hace |
|---|---|
| `src/main.rs` | interfaz (egui) y modo `--cli` |
| `src/pipeline.rs` | por archivo: imagen → PDF, OCR con LiteParse, escribir las salidas |
| `src/pdf_ocr.rs` | capa de texto invisible sobre cada página (respeta CropBox y `/Rotate`) |
| `src/office.rs` | Markdown de LiteParse → Word sencillo y Excel |
| `src/docx_layout.rs` | Word con diseño: bloques de LiteParse → páginas, columnas, tablas e imágenes |
| `src/raster.rs` | análisis de la imagen de la página: negrita, color, remates, líneas de tabla, gráficos |
| `src/fonts.rs` | anchos de Times y Helvetica para estimar el tamaño de letra del texto escaneado |
| `src/download.rs` | descarga de `tessdata_best` y de OCRia-nano (`liteparse::models::pull`) |
| `src/paths.rs` | carpeta `data/` portable |
