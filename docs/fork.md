# El fork de PdfCraft

`upstream/` es un submódulo de **[manoloGith/pdfcraft](https://github.com/manoloGith/pdfcraft)**, un
fork de `storytold/pdfcraft`, en la rama **`dexpdfcraft/android`**. La rama es el `main` de upstream
más unos pocos commits que DexPdfCraft necesita para que la interfaz compile y se distribuya en
Android:

| Commit | Por qué |
|---|---|
| Sin logotipos de ArtCraft (`crates/ui-egui/src/brand.rs`, `dialogs/about.rs`) | Son marcas que las versiones modificadas deben quitar (`docs/brand/LICENSE-brand.txt`): ni la marca de la tarjeta de la comunidad ni el logotipo de «Acerca de». |
| Fuentes de `/system/fonts` (`crates/ui-egui/src/fonts.rs`, módulo `android`) | El catálogo de fuentes de craft-libs no conoce Android (lo trata como un sistema sin fuentes instaladas). En Android las fuentes de reserva de la interfaz se buscan en `/system/fonts` por nombre de archivo y escritura (Noto, el CJK). |
| «Acerca de» de la app (`crates/ui-egui/src/product.rs`, `dialogs/about.rs`) | DexPdfCraft se presenta con su nombre y versión, y PdfCraft aparece como su base. |
| Sin botón de Discord en la barra de título (`product.rs`, `chrome.rs`) | `Product.discord_button = false` lo quita; sin `Product` se ve como en upstream. Ayuda ▸ Discord sigue. |
| `rfd` y `arboard` reales (`crates/ui-egui/Cargo.toml`, como upstream) | Hasta la 0.3 el fork los cambiaba por shims. Desde que craft-libs los usa directamente ya no bastaba: ahora DexPdfCraft parchea las crates reales con un backend Android (`craft-android/vendor`, ver su `README.md`) y el fork no toca sus dependencias. |

Además, el `Cargo.toml` raíz de DexPdfCraft parchea `craft-platform` de craft-libs
(`craft-android/vendor/craft-platform`), que compilaba en Android el portapapeles de Wayland y X11.

## Trabajar en el fork

En `upstream/`, `origin` es el fork y `storytold` es el proyecto original:

```bash
git -C upstream checkout dexpdfcraft/android
```

Después de hacer commit en `upstream/`, sube la rama y registra aquí el nuevo commit del submódulo:

```bash
git -C upstream push origin dexpdfcraft/android
```

```bash
git add upstream && git commit -m "upstream: …"
```

Un clon nuevo solo necesita `git clone --recursive` (o `git submodule update --init`).

## Actualizar a una versión nueva de PdfCraft

```bash
scripts/sync-upstream.sh
```

El script rebasa `dexpdfcraft/android` sobre el `main` de storytold, comprueba que los
`[patch.crates-io]` de este workspace siguen coincidiendo con los de upstream y vuelve a tomar su
`Cargo.lock`. Luego hay que compilar y probar, subir la rama con `--force-with-lease` y hacer commit
del submódulo.

Los cambios que puedan servir a todos, como los shims, se pueden proponer a storytold más adelante
como pull request.
