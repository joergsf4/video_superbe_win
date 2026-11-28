//! Baut den H.265/HEVC-Decoder libde265 (LGPL, vendor/libde265) statisch in die EXE ein.
//! Windows hat für Programme ohne Installation keinen HEVC-Decoder; so laufen iPhone/GoPro-Videos trotzdem.

fn main() {
    let dir = "vendor/libde265";
    let mut b = cc::Build::new();
    b.cpp(true)
        .include("vendor")
        .include("vendor/libde265")
        .define("HAVE_SSE4_1", None)
        .flag("-msse4.1")
        .define("LIBDE265_STATIC_BUILD", None)
        .define("NDEBUG", None)
        .flag("-fno-exceptions")
        .flag("-O2")
        .warnings(false);
    let mut files: Vec<_> = ["", "/x86"]
        .iter()
        .flat_map(|sub| std::fs::read_dir(format!("{dir}{sub}")).expect("vendor/libde265"))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "cc"))
        .collect();
    files.sort();
    for f in &files {
        b.file(f);
        println!("cargo:rerun-if-changed={}", f.display());
    }
    b.compile("de265");
    // Bedingungsvariablen für Windows (C-Datei aus libde265/extra)
    cc::Build::new().file("vendor/extra/win32cond.c").warnings(false).compile("win32cond");
    println!("cargo:rerun-if-changed=vendor/extra/win32cond.c");
    // C++-Laufzeit (libc++ aus llvm-mingw), statisch
    println!("cargo:rustc-link-lib=static=c++");
    ffmpeg();
    println!("cargo:rerun-if-changed=build.rs");
}

/// H.264-Decoder aus FFmpeg (libavcodec/libavutil, LGPL, vendor/ffmpeg): nur für H.264, das Windows nicht kann (10 Bit,
/// 4:2:2, 4:4:4). Die Dateiliste und `config.h` stammen aus einem minimalen `configure` (siehe vendor/ffmpeg/README.md).
fn ffmpeg() {
    let dir = "vendor/ffmpeg";
    let list = std::fs::read_to_string(format!("{dir}/SOURCES.txt")).expect("vendor/ffmpeg/SOURCES.txt");
    let mut b = cc::Build::new();
    b.include(dir)
        .std("c17")
        .define("HAVE_AV_CONFIG_H", None)
        .define("_ISOC11_SOURCE", None)
        .define("_FILE_OFFSET_BITS", "64")
        .define("_LARGEFILE_SOURCE", None)
        .define("WIN32_LEAN_AND_MEAN", None)
        .define("__USE_MINGW_ANSI_STDIO", "1")
        .define("_POSIX_C_SOURCE", "200112")
        .define("_XOPEN_SOURCE", "600")
        // positionsunabhängiger Inline-Assembler (CABAC-Tabellen RIP-relativ); ohne PIC adressiert er mit 32 Bit und
        // stürzt ab, weil die EXE oberhalb von 4 GB geladen wird (ASLR)
        .define("PIC", None)
        .flag("-U__STRICT_ANSI__")
        .flag("-O3")
        .flag("-fomit-frame-pointer")
        .flag("-fno-math-errno")
        .flag("-fno-signed-zeros")
        .flag("-mstack-alignment=16")
        .warnings(false);
    for f in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        b.file(format!("{dir}/{f}.c"));
    }
    b.compile("ffh264");
    cc::Build::new().include(dir).std("c17").file("vendor/extra/vsb_h264.c").flag("-O2").warnings(false).compile("vsb_h264");
    println!("cargo:rerun-if-changed=vendor/extra/vsb_h264.c");
    println!("cargo:rerun-if-changed={dir}/SOURCES.txt");
    // Windows-Bibliotheken, die libavutil braucht (Zufallszahlen für Hash-Tabellen)
    println!("cargo:rustc-link-lib=bcrypt");
    println!("cargo:rerun-if-changed=build.rs");
}
