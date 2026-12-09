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

Interfaz (Slint, estilo macOS):

- **Visor** del PDF o la imagen seleccionada, con zoom (botones, `+`/`-`, Ctrl + rueda, ajustar
  al ancho o a la página) y cambio de página (flechas, AvPág/RePág).
- **Detectar tablas** (icono de tabla con lupa): marca en azul cada tabla, también las que **no
  tienen bordes dibujados** y las que **siguen en la página siguiente** (se unen en una sola, con
  la cabecera una vez). Sobre cada una aparece **«Exportar tabla N»** (Excel, CSV, Word o
  Markdown, solo esa tabla) y **×** para quitarla si no es una tabla.
- **Recuadro** (icono de selección): se arrastra sobre la página y se busca una tabla solo
  dentro de lo marcado, sin los filtros de la detección automática. Sustituye a las tablas
  detectadas que queden dentro. Si el documento no se había analizado, se analiza antes. `Esc`
  sale de la herramienta.
- **Configuración** (engranaje): motor de OCR, idiomas, resolución, contraseña del PDF, modelos
  y datos.
- Las tablas sin bordes también salen en el Word y en el Excel (una hoja por tabla, uniendo las
  que continúan tras un salto de página).

Todo lo descargado se guarda en `data/` junto al ejecutable, así que la carpeta se puede mover o
copiar a un USB. Si esa carpeta no se puede escribir, se usa la carpeta de datos del usuario.

![LiteOCR](docs/captura.png)

## Descargar

Cada push que toca `tools/liteocr/` ejecuta el workflow **LiteOCR**
(`.github/workflows/liteocr.yml`) en Windows: compila, pasa los tests, hace una prueba de OCR
real y deja **solo `liteocr.exe`** como artefacto (`liteocr-exe`): basta con sustituirlo en la
carpeta portable que ya tiene `pdfium.dll`, las DLL de Visual C++ y `data/` con los modelos.
También se puede lanzar a mano desde la pestaña *Actions*. Si cambia algo más que el
ejecutable, el zip completo se genera con `packaging/empaquetar.sh` (ver «Compilar»).

Contenido de la carpeta portable:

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
liteocr.exe --cli [--ocria | --tesseract] --tablas archivo.pdf    # tablas encontradas, en Markdown
```

## Código

| Archivo | Qué hace |
|---|---|
| `src/main.rs` | arranque y modo `--cli` |
| `src/gui.rs` + `ui/app.slint` | interfaz (Slint): lista, visor, tablas, recuadro, configuración |
| `src/tables.rs` | tablas sin bordes, tablas en un recuadro, uniones tras salto de página, exportar una tabla |
| `src/pipeline.rs` | por archivo: imagen → PDF, OCR con LiteParse, escribir las salidas |
| `src/pdf_ocr.rs` | capa de texto invisible sobre cada página (respeta CropBox y `/Rotate`) |
| `src/office.rs` | Markdown de LiteParse → Word sencillo y Excel |
| `src/docx_layout.rs` | Word con diseño: bloques de LiteParse → páginas, columnas, tablas e imágenes |
| `src/raster.rs` | análisis de la imagen de la página: negrita, color, remates, líneas de tabla, gráficos |
| `src/fonts.rs` | anchos de Times y Helvetica para estimar el tamaño de letra del texto escaneado |
| `src/download.rs` | descarga de `tessdata_best` y de OCRia-nano (`liteparse::models::pull`) |
| `src/paths.rs` | carpeta `data/` portable |

La interfaz usa [Slint](https://slint.dev) con su licencia *Royalty-free 2.0*, que pide mostrar
el aviso «Made with Slint»: está en Configuración › Acerca de.
