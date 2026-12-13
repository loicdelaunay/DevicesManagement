#!/usr/bin/env python3
"""Icône de Relais : source unique de la géométrie et des couleurs.

Un téléphone relaie une notification (en ambre) vers un ordinateur.

Produit :
  assets/icon/relais.svg          icône complète (1024 px)
  assets/icon/relais-small.svg    variante simplifiée pour 16-24 px
  assets/icon/relais-symbol.svg   silhouette monochrome (24 px)
  crates/relais-ui/ui/app-icon*.svg            icônes de fenêtre et de zone de notification
  apps/android/app/src/main/res/drawable/ic_*  icône adaptative, monochrome, notification
et, si `resvg` et ImageMagick (`convert`) sont installés :
  apps/desktop/assets/icon.png (1024 px), icon.ico (16 à 256 px), icon.svg
  assets/icon/relais-256.png (icône des menus Linux)

Usage : python3 assets/icon/generate.py
"""

from __future__ import annotations

import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "assets" / "icon"
UI = ROOT / "crates" / "relais-ui" / "ui"
DRAWABLE = ROOT / "apps" / "android" / "app" / "src" / "main" / "res" / "drawable"
DESKTOP = ROOT / "apps" / "desktop" / "assets"

# Palette (Material 3, teinte bleue de l'application).
BG_START = "#5F7EF2"
BG_END = "#2B3C9C"
WHITE = "#FFFFFF"
SCREEN = "#DCE3FF"
SPEAKER = "#B6C2F2"
ACCENT = "#FFB547"

# Icône complète, repère 1024 × 1024 : (x, y, largeur, hauteur, rayon, couleur).
RECTS = [
    # Ordinateur
    (452, 372, 400, 290, 40, WHITE),
    (482, 402, 340, 230, 18, SCREEN),
    (626, 662, 52, 58, 0, WHITE),
    (562, 710, 180, 32, 16, WHITE),
    (606, 428, 192, 64, 18, ACCENT),
    # Téléphone
    (172, 452, 240, 424, 50, WHITE),
    (196, 494, 192, 340, 20, SCREEN),
    (264, 471, 56, 10, 5, SPEAKER),
    (214, 514, 156, 58, 16, ACCENT),
]
# Flèche de relais (traits blancs arrondis).
STROKE = 34
STROKES = [
    "M292 416C292 262 452 208 616 254",
    "M582 194L646 262L566 302",
]
TILE = (64, 64, 896, 896, 208)  # fond arrondi

# Variante pour les petites tailles, repère 64 × 64 (aligné sur la grille de 16 px).
SMALL_RECTS = [
    (28, 16, 32, 24, 3, WHITE),
    (40, 40, 8, 4, 0, WHITE),
    (36, 44, 16, 4, 2, WHITE),
    (36, 20, 20, 8, 2, ACCENT),
    (4, 20, 20, 40, 4, WHITE),
    (8, 24, 12, 8, 2, ACCENT),
]

# Silhouette monochrome, repère 24 × 24 (style Material Symbols).
SYMBOL_FILLS = [
    # Téléphone plein, notification évidée.
    (
        "M4 9.5h4.5a1.5 1.5 0 0 1 1.5 1.5v9.5a1.5 1.5 0 0 1-1.5 1.5H4"
        "a1.5 1.5 0 0 1-1.5-1.5V11A1.5 1.5 0 0 1 4 9.5ZM4 11.5v2h4.5v-2Z",
        True,
    ),
    # Notification arrivée sur l'ordinateur.
    ("M15.8 11.6h3a.6.6 0 0 1 .6.6v.8a.6.6 0 0 1-.6.6h-3a.6.6 0 0 1-.6-.6v-.8a.6.6 0 0 1 .6-.6Z", False),
]
SYMBOL_STROKE = 1.8
SYMBOL_STROKES = [
    "M13.4 9.9h7.2a1 1 0 0 1 1 1v4.6a1 1 0 0 1-1 1h-7.2a1 1 0 0 1-1-1v-4.6a1 1 0 0 1 1-1Z",
    "M17 16.5v3M14.5 20.2h5",
    "M6.2 7.8C6.2 4.4 9.6 2.8 13.4 3.6",
    "M12.2 1.6L14.2 3.8L11.8 5.2",
]


def rect_path(x: float, y: float, w: float, h: float, r: float) -> str:
    """Rectangle arrondi en chemin (commun au SVG et aux vecteurs Android)."""
    if r <= 0:
        return f"M{x} {y}h{w}v{h}h{-w}Z"
    return (
        f"M{x + r} {y}h{w - 2 * r}a{r} {r} 0 0 1 {r} {r}v{h - 2 * r}"
        f"a{r} {r} 0 0 1 {-r} {r}h{-(w - 2 * r)}a{r} {r} 0 0 1 {-r} {-r}"
        f"v{-(h - 2 * r)}a{r} {r} 0 0 1 {r} {-r}Z"
    )


def g(n: float) -> str:
    """Nombre compact."""
    return f"{n:.2f}".rstrip("0").rstrip(".")


# ------------------------------------------------------------------ SVG


def svg_full() -> str:
    x, y, w, h, r = TILE
    shapes = "\n".join(
        f'  <rect x="{rx}" y="{ry}" width="{rw}" height="{rh}"'
        + (f' rx="{rr}"' if rr else "")
        + f' fill="{c}"/>'
        for rx, ry, rw, rh, rr, c in RECTS
    )
    strokes = "\n".join(f'  <path d="{d}"/>' for d in STROKES)
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <!-- Relais : un téléphone relaie une notification vers un ordinateur. -->
  <defs>
    <linearGradient id="bg" gradientUnits="userSpaceOnUse" x1="{x}" y1="{y}" x2="{x + w}" y2="{y + h}">
      <stop offset="0" stop-color="{BG_START}"/>
      <stop offset="1" stop-color="{BG_END}"/>
    </linearGradient>
    <radialGradient id="glow" gradientUnits="userSpaceOnUse" cx="260" cy="200" r="760">
      <stop offset="0" stop-color="#FFFFFF" stop-opacity="0.2"/>
      <stop offset="1" stop-color="#FFFFFF" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="url(#bg)"/>
  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="url(#glow)"/>
{shapes}
  <g fill="none" stroke="{WHITE}" stroke-width="{STROKE}" stroke-linecap="round" stroke-linejoin="round">
{strokes}
  </g>
</svg>
"""


def svg_small() -> str:
    shapes = "\n".join(
        f'  <rect x="{x}" y="{y}" width="{w}" height="{h}"'
        + (f' rx="{r}"' if r else "")
        + f' fill="{c}"/>'
        for x, y, w, h, r, c in SMALL_RECTS
    )
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
  <!-- Relais, variante pour les petites tailles (16 à 24 px). -->
  <defs>
    <linearGradient id="bg" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="64" y2="64">
      <stop offset="0" stop-color="{BG_START}"/>
      <stop offset="1" stop-color="{BG_END}"/>
    </linearGradient>
  </defs>
  <rect width="64" height="64" rx="14" fill="url(#bg)"/>
{shapes}
</svg>
"""


def svg_symbol(color: str = "#000000") -> str:
    fills = "\n".join(
        f'  <path fill="{color}"' + (' fill-rule="evenodd"' if evenodd else "") + f' d="{d}"/>'
        for d, evenodd in SYMBOL_FILLS
    )
    strokes = "\n".join(f'    <path d="{d}"/>' for d in SYMBOL_STROKES)
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
  <!-- Relais, silhouette monochrome. -->
{fills}
  <g fill="none" stroke="{color}" stroke-width="{SYMBOL_STROKE}" stroke-linecap="round" stroke-linejoin="round">
{strokes}
  </g>
</svg>
"""


# ------------------------------------------------------------- Android

HEADER = '<?xml version="1.0" encoding="utf-8"?>\n<!-- Généré par assets/icon/generate.py : ne pas modifier à la main. -->\n'


def argb(color: str, alpha: str = "FF") -> str:
    return f"#{alpha}{color.lstrip('#').upper()}"


def android_foreground() -> str:
    """Premier plan de l'icône adaptative : dessin centré dans la zone sûre (66 dp)."""
    scale = 0.64
    # Centre du dessin (flèche comprise) ramené au centre du repère.
    ty = (512 - 526.5) * scale
    paths = "\n".join(
        f'        <path android:fillColor="{argb(c)}" android:pathData="{rect_path(x, y, w, h, r)}" />'
        for x, y, w, h, r, c in RECTS
    )
    strokes = "\n".join(
        f'        <path android:strokeColor="{argb(WHITE)}" android:strokeWidth="{STROKE}"\n'
        f'            android:strokeLineCap="round" android:strokeLineJoin="round" android:pathData="{d}" />'
        for d in STROKES
    )
    return f"""{HEADER}<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="1024"
    android:viewportHeight="1024">
    <group
        android:pivotX="512"
        android:pivotY="512"
        android:scaleX="{scale}"
        android:scaleY="{scale}"
        android:translateY="{g(ty)}">
{paths}
{strokes}
    </group>
</vector>
"""


def android_background() -> str:
    return f"""{HEADER}<vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <path android:pathData="M0,0h108v108h-108z">
        <aapt:attr name="android:fillColor">
            <gradient
                android:type="linear"
                android:startX="0"
                android:startY="0"
                android:endX="108"
                android:endY="108">
                <item android:offset="0" android:color="{argb(BG_START)}" />
                <item android:offset="1" android:color="{argb(BG_END)}" />
            </gradient>
        </aapt:attr>
    </path>
    <path android:pathData="M0,0h108v108h-108z">
        <aapt:attr name="android:fillColor">
            <gradient
                android:type="radial"
                android:centerX="27"
                android:centerY="21"
                android:gradientRadius="80">
                <item android:offset="0" android:color="#33FFFFFF" />
                <item android:offset="1" android:color="#00FFFFFF" />
            </gradient>
        </aapt:attr>
    </path>
</vector>
"""


def android_symbol(size_dp: int, scale: float, color: str) -> str:
    """Silhouette : icône à thème (108 dp) ou icône de notification (24 dp)."""
    viewport = 24 if size_dp == 24 else 108
    # Centre de la silhouette ramené au centre du repère.
    tx = viewport / 2 - 12.05 * scale
    ty = viewport / 2 - 11.8 * scale
    fills = "\n".join(
        f'        <path android:fillColor="{color}"'
        + (' android:fillType="evenOdd"' if evenodd else "")
        + f' android:pathData="{d}" />'
        for d, evenodd in SYMBOL_FILLS
    )
    strokes = "\n".join(
        f'        <path android:strokeColor="{color}" android:strokeWidth="{SYMBOL_STROKE}"\n'
        f'            android:strokeLineCap="round" android:strokeLineJoin="round" android:pathData="{d}" />'
        for d in SYMBOL_STROKES
    )
    return f"""{HEADER}<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="{size_dp}dp"
    android:height="{size_dp}dp"
    android:viewportWidth="{g(viewport)}"
    android:viewportHeight="{g(viewport)}">
    <group
        android:scaleX="{g(scale)}"
        android:scaleY="{g(scale)}"
        android:translateX="{g(tx)}"
        android:translateY="{g(ty)}">
{fills}
{strokes}
    </group>
</vector>
"""


# ------------------------------------------------------------- Images


def render(svg: Path, size: int, out: Path) -> None:
    subprocess.run(["resvg", "-w", str(size), "-h", str(size), str(svg), str(out)], check=True)


def raster() -> None:
    if not (shutil.which("resvg") and shutil.which("convert")):
        print("resvg ou ImageMagick absent : PNG et ICO non régénérés.")
        return
    DESKTOP.mkdir(parents=True, exist_ok=True)
    render(OUT / "relais.svg", 1024, DESKTOP / "icon.png")
    render(OUT / "relais.svg", 256, OUT / "relais-256.png")
    with tempfile.TemporaryDirectory() as tmp:
        layers = []
        for size in (16, 24, 32, 48, 64, 128, 256):
            src = OUT / ("relais-small.svg" if size <= 24 else "relais.svg")
            png = Path(tmp) / f"{size}.png"
            render(src, size, png)
            layers.append(str(png))
        subprocess.run(["convert", *layers, str(DESKTOP / "icon.ico")], check=True)
    shutil.copyfile(OUT / "relais.svg", DESKTOP / "icon.svg")


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    files = {
        OUT / "relais.svg": svg_full(),
        OUT / "relais-small.svg": svg_small(),
        OUT / "relais-symbol.svg": svg_symbol(),
        UI / "app-icon.svg": svg_full(),
        UI / "app-icon-small.svg": svg_small(),
        DRAWABLE / "ic_launcher_foreground.xml": android_foreground(),
        DRAWABLE / "ic_launcher_background.xml": android_background(),
        DRAWABLE / "ic_launcher_monochrome.xml": android_symbol(108, 2.0, "#FF000000"),
        DRAWABLE / "ic_notification.xml": android_symbol(24, 1.0, "#FFFFFFFF"),
    }
    for path, text in files.items():
        path.write_text(text, encoding="utf-8")
        print(path.relative_to(ROOT))
    raster()


if __name__ == "__main__":
    main()
