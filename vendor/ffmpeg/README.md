# FFmpeg (Ausschnitt): H.264-Decoder

Quelle: FFmpeg **n7.1.1** (https://github.com/FFmpeg/FFmpeg, Tag `n7.1.1`), Lizenz **LGPL 2.1 oder später**
(`COPYING.LGPLv2.1`). Keine GPL-Teile.

Gebraucht wird nur der H.264-Decoder aus libavcodec mit libavutil: für H.264, das Windows nicht decodieren kann
(High 10, High 4:2:2, High 4:4:4, z. B. Panasonic GH5 „10bit 4:2:2“). Alles andere decodiert weiter Windows.
`build.rs` übersetzt die Dateien aus `SOURCES.txt` statisch in die EXE (ohne Assembler, ohne NASM).

## Wie dieser Ausschnitt entstand

1. Minimal konfiguriert (Git Bash, llvm-mingw im PATH, `TMPDIR` auf ein beschreibbares Verzeichnis):

   ```
   configure --target-os=mingw32 --arch=x86_64 --enable-cross-compile --cc=x86_64-w64-mingw32-clang \
     --ar=llvm-ar --ranlib=llvm-ranlib --nm=llvm-nm --strip=llvm-strip --pkg-config=false \
     --disable-everything --disable-programs --disable-doc --disable-network --disable-autodetect --disable-debug \
     --disable-avdevice --disable-avformat --disable-swresample --disable-swscale --disable-postproc --disable-avfilter \
     --disable-x86asm --enable-static --disable-shared --enable-decoder=h264 --enable-w32threads
   ```

2. `libavcodec` und `libavutil` gebaut; die dabei übersetzten Dateien stehen in `SOURCES.txt`. Dazu kommt
   `libavcodec/aom_film_grain.c`: `h2645_sei.c` braucht es, die Makefiles von 7.1.1 binden es aber nur für HEVC ein.
3. Mit `clang -MM` die tatsächlich eingebundenen Header und Vorlagen ermittelt und nur diese kopiert, dazu die von
   `configure` erzeugten Dateien (`config.h`, `config_components.h`, `libavutil/avconfig.h`, `libavutil/ffversion.h`,
   `libavcodec/codec_list.c`, `parser_list.c`, `bsf_list.c`).

Die Dateien sind unverändert. Die C-Schicht, über die das Programm den Decoder anspricht, liegt in
`vendor/extra/vsb_h264.c`.
