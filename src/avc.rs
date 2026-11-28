//! H.264, das Windows nicht decodieren kann: High 10, High 4:2:2 (z. B. Panasonic GH5 „10bit 4:2:2“), High 4:4:4 (#10).
//! Die MP4-Spur wird selbst gelesen (wie bei HEVC, `hevc::parse_file_any`) und mit libavcodec aus FFmpeg decodiert
//! (vendor/ffmpeg, LGPL, nur der H.264-Decoder; C-Schicht vendor/extra/vsb_h264.c).

use crate::hevc::{Conv, Track};
use crate::video::{Frame, Info};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::raw::{c_int, c_void};
use std::path::Path;

mod ffi {
    use std::os::raw::{c_int, c_longlong, c_uchar, c_void};

    #[repr(C)]
    pub struct Picture {
        pub width: c_int,
        pub height: c_int,
        pub bits: c_int,
        pub log2_chroma_w: c_int,
        pub log2_chroma_h: c_int,
        pub full_range: c_int,
        pub matrix: c_int,
        pub transfer: c_int,
        pub pts: c_longlong,
        pub plane: [*const c_uchar; 3],
        pub stride: [c_int; 3],
    }

    unsafe extern "C" {
        pub fn vsb_h264_open(avcc: *const c_uchar, len: c_int, threads: c_int) -> *mut c_void;
        pub fn vsb_h264_send(h: *mut c_void, data: *const c_uchar, len: c_int, pts: c_longlong) -> c_int;
        pub fn vsb_h264_receive(h: *mut c_void, out: *mut Picture) -> c_int;
        pub fn vsb_h264_flush(h: *mut c_void);
        pub fn vsb_h264_close(h: *mut c_void);
    }
}

pub struct AvcSource {
    file: File,
    track: Track,
    h: *mut c_void,
    /// Indizes der anzeigbaren Samples (pts ≥ 0), nach Anzeigezeit sortiert; Schlüsselbilder (Decodierreihenfolge)
    order: Vec<usize>,
    syncs: Vec<usize>,
    /// nächstes zu fütterndes Sample (Decodierreihenfolge); alles gefüttert und geleert
    fed: usize,
    drained: bool,
    started: bool,
    /// größte bisher ausgegebene Anzeigezeit
    out_max: i64,
    /// decodierte Bilder in Zeitnähe (Anzeigezeit → Bild)
    pending: BTreeMap<i64, Frame>,
    step_used: usize,
    pub info: Info,
    buf: Vec<u8>,
}

// Der Decoder wird nur von einem Thread zugleich benutzt (wie `HevcSource`).
unsafe impl Send for AvcSource {}

impl AvcSource {
    /// Öffnet die H.264-Spur einer MP4/MOV-Datei und decodiert das erste Bild (Größe, Bildrate).
    pub fn open(path: &Path) -> Result<Self, String> {
        let track = crate::hevc::parse_file_any(path)?;
        if !track.is_avc() {
            return Err("Keine H.264-Videospur".into());
        }
        let file = File::open(path).map_err(|e| e.to_string())?;
        let threads = std::env::var("VSB_H264_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(8) as c_int);
        let h = unsafe { ffi::vsb_h264_open(track.avcc.as_ptr(), track.avcc.len() as c_int, threads) };
        if h.is_null() {
            return Err("H.264-Decoder ließ sich nicht starten".into());
        }
        let mut order: Vec<usize> = (0..track.samples.len()).filter(|&i| track.samples[i].pts >= 0).collect();
        order.sort_by_key(|&i| track.samples[i].pts);
        let syncs: Vec<usize> = (0..track.samples.len()).filter(|&i| track.samples[i].sync).collect();
        let mut s = AvcSource { file, track, h, order, syncs, fed: 0, drained: false, started: false, out_max: i64::MIN, pending: BTreeMap::new(), step_used: 1, info: Info::default(), buf: vec![] };
        if s.order.is_empty() || s.syncs.is_empty() {
            return Err("Die Videospur enthält keine Bilder".into());
        }
        let n = s.order.len();
        let span = (s.track.samples[s.order[n - 1]].pts - s.track.samples[s.order[0]].pts) as f64 / s.track.timescale as f64;
        let fps = if n > 1 { (n - 1) as f64 / span.max(1e-6) } else { 30.0 };
        s.info.fps = fps;
        let first = s.frame_at(0.0, 1).ok_or("Erstes Bild nicht decodierbar")?;
        s.info = Info {
            duration: s.track.duration_ticks as f64 / s.track.timescale as f64,
            width: first.width as u32,
            height: first.height as u32,
            fps,
            has_video: true,
            has_audio: s.track.audio,
            rotation: 0, // das gelieferte Bild ist bereits gedreht
            hdr: false,
        };
        Ok(s)
    }

    /// Neu aufsetzen ab dem Schlüsselbild `from` (Decodierreihenfolge).
    fn restart(&mut self, from: usize) {
        unsafe { ffi::vsb_h264_flush(self.h) };
        self.fed = from;
        self.drained = false;
        self.started = true;
        self.out_max = i64::MIN;
        self.pending.clear();
    }

    /// Fertige Bilder abholen; nur Bilder ab `keep_from` (Anzeigezeit) werden umgerechnet und behalten.
    fn collect(&mut self, keep_from: i64, step: usize) {
        loop {
            let mut pic = std::mem::MaybeUninit::<ffi::Picture>::uninit();
            let r = unsafe { ffi::vsb_h264_receive(self.h, pic.as_mut_ptr()) };
            if r != 0 {
                break;
            }
            let pic = unsafe { pic.assume_init() };
            let pts = pic.pts;
            self.out_max = self.out_max.max(pts);
            if pts >= keep_from {
                if let Some(f) = self.convert(&pic, step) {
                    self.pending.insert(pts, f);
                }
            }
        }
    }

    /// Nächstes Sample in den Decoder geben (bei vollem Decoder erst Bilder abholen); `false` am Ende der Spur.
    fn feed_one(&mut self, keep_from: i64, step: usize) -> bool {
        let Some(s) = self.track.samples.get(self.fed).cloned() else {
            if !self.drained {
                unsafe { ffi::vsb_h264_send(self.h, std::ptr::null(), 0, 0) };
                self.drained = true;
                self.collect(keep_from, step);
            }
            return false;
        };
        self.fed += 1;
        self.buf.resize(s.size as usize, 0);
        if self.file.seek(SeekFrom::Start(s.offset)).is_err() || self.file.read_exact(&mut self.buf).is_err() {
            return true;
        }
        for _ in 0..64 {
            let r = unsafe { ffi::vsb_h264_send(self.h, self.buf.as_ptr(), self.buf.len() as c_int, s.pts) };
            self.collect(keep_from, step);
            if r != 1 {
                break;
            }
        }
        true
    }

    /// YUV (8–12 Bit, 4:2:0/4:2:2/4:4:4) → RGBA, mit Abtastschritt `step` und Drehung aus der Spur.
    fn convert(&self, p: &ffi::Picture, step: usize) -> Option<Frame> {
        let (w, h) = (p.width as usize, p.height as usize);
        if w == 0 || h == 0 || p.plane[0].is_null() {
            return None;
        }
        let wide = p.bits > 8;
        let shift = (p.bits - 8).max(0) as u32;
        let chroma = !p.plane[1].is_null() && !p.plane[2].is_null();
        let (xs, ys) = (p.log2_chroma_w as usize, p.log2_chroma_h as usize);
        // Ebenen als Adressen: die Bänder werden parallel gerechnet (Zeiger sind nicht `Send`)
        let planes = [p.plane[0] as usize, p.plane[1] as usize, p.plane[2] as usize];
        let strides = p.stride;
        let rd = |pl: usize, x: usize, y: usize| -> i32 {
            unsafe {
                let base = (planes[pl] as *const u8).offset(y as isize * strides[pl] as isize);
                if wide { ((base.add(x * 2) as *const u16).read_unaligned() >> shift) as i32 } else { *base.add(x) as i32 }
            }
        };
        let conv = Conv::new(p.full_range != 0, p.matrix as u8, w).with_transfer(p.transfer as u8);
        let (ow, oh) = (w / step, h / step);
        let mut out = vec![255u8; ow * oh * 4];
        crate::render::par_rows(&mut out, ow * 4, |oy0, band| {
            for (r, row) in band.chunks_mut(ow * 4).enumerate() {
                let y = (oy0 + r) * step;
                for ox in 0..ow {
                    let x = ox * step;
                    let (u, v) = if chroma { (rd(1, x >> xs, y >> ys), rd(2, x >> xs, y >> ys)) } else { (128, 128) };
                    row[ox * 4..ox * 4 + 3].copy_from_slice(&conv.rgb(rd(0, x, y), u, v));
                }
            }
        });
        let (fw, fh, rgba) = crate::video::rotate(out, ow, oh, self.track.rotation);
        Some(Frame { width: fw, height: fh, rgba, time: p.pts as f64 / self.track.timescale as f64 })
    }

    /// Bild, das zur Quellzeit `t` (Sekunden) angezeigt wird. `step` = Abtastschritt (2 = halbe Auflösung).
    pub fn frame_at(&mut self, t: f64, step: usize) -> Option<Frame> {
        let step = step.max(1);
        if step != self.step_used {
            self.step_used = step;
            self.started = false;
            self.pending.clear();
        }
        let ts = (t.max(0.0) * self.track.timescale as f64).round() as i64;
        let pos = self.order.partition_point(|&i| self.track.samples[i].pts <= ts);
        let ti = self.order[pos.saturating_sub(1)];
        let target = self.track.samples[ti].pts;
        let dt = (self.track.timescale as f64 / self.info.fps.max(1.0)).max(1.0) as i64;
        if let Some(f) = self.pending.get(&target) {
            return Some(Frame { width: f.width, height: f.height, rgba: f.rgba.clone(), time: f.time });
        }
        // weiterlesen, solange das Ziel vorwärts in der Nähe liegt; sonst ab dem Schlüsselbild davor neu aufsetzen
        let near = self.started && target > self.out_max - dt && target - self.out_max.max(0) < 3 * self.track.timescale as i64;
        if !near {
            let s = match self.syncs.partition_point(|&s| s <= ti) {
                0 => self.syncs[0],
                n => self.syncs[n - 1],
            };
            self.restart(s);
        }
        let keep_from = target - 2 * dt;
        while self.out_max <= target {
            if !self.feed_one(keep_from, step) {
                break;
            }
        }
        // nur Bilder in Zeitnähe behalten
        self.pending = self.pending.split_off(&keep_from);
        // Anfang mit offener GOP: die ersten Bilder sind nicht decodierbar, dann das erste vorhandene danach
        let f = self.pending.range(..=ts).next_back().or_else(|| self.pending.range(ts..).next()).map(|(_, f)| Frame { width: f.width, height: f.height, rgba: f.rgba.clone(), time: f.time });
        if self.drained {
            self.started = false; // nach dem Leeren ist ein Neustart nötig
        }
        f
    }
}

impl Drop for AvcSource {
    fn drop(&mut self) {
        unsafe { ffi::vsb_h264_close(self.h) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mad(a: &[u8], b: &[u8]) -> f64 {
        a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64).sum::<u64>() as f64 / a.len().max(1) as f64
    }

    /// GH5 „10bit 4:2:2“ (#10): Bilder decodierbar, jedes Folgebild neu, Sprünge treffen, Farben plausibel, Tempo.
    #[test]
    fn decodes_h264_high_422_10bit() {
        let Some(path) = crate::video::ts_tests_samples(&["mp4"]).into_iter().find(|p| p.to_string_lossy().contains("422")) else {
            eprintln!("keine 4:2:2-Beispieldatei, Test übersprungen");
            return;
        };
        assert!(crate::video::unsupported_h264(&path).is_some(), "Windows kann die Datei nicht selbst");
        let mut s = AvcSource::open(&path).expect("öffnen");
        let fps = s.info.fps;
        eprintln!("{:?}", s.info);
        assert!(s.info.width >= 1920 && fps > 20.0);
        // Folgebilder ab 1,0 s
        let t0 = std::time::Instant::now();
        let mut prev: Option<Vec<u8>> = None;
        let n = 50;
        for i in 0..n {
            let t = 1.0 + i as f64 / fps;
            let f = s.frame_at(t + 1e-4, 2).expect("Bild");
            assert!((f.time - t).abs() < 0.5 / fps, "Bild bei {t:.3} hat Zeit {:.3}", f.time);
            if let Some(p) = &prev {
                assert!(mad(p, &f.rgba) > 0.01, "Bild bei {t:.3} wiederholt das vorige");
            }
            prev = Some(f.rgba);
        }
        let el = t0.elapsed().as_secs_f64();
        eprintln!("{n} Bilder (halbe Auflösung) in {el:.2} s = {:.0} Bilder/s", n as f64 / el);
        // Farben: kein grünes oder magentafarbenes Bild (typischer Fehler bei falscher Chroma-Lage), nicht einfarbig
        let f = s.frame_at(2.0, 1).unwrap();
        let px = f.rgba.len() / 4;
        let mean = |c: usize| f.rgba.chunks(4).map(|p| p[c] as f64).sum::<f64>() / px as f64;
        let (r, g, b) = (mean(0), mean(1), mean(2));
        eprintln!("Mittel R {r:.0} G {g:.0} B {b:.0}");
        assert!(g < r + 60.0 && g < b + 60.0 && (r + g + b) / 3.0 > 15.0, "Farben unplausibel: {r:.0}/{g:.0}/{b:.0}");
        if let Some(dir) = std::env::var_os("VSB_SAVE_FRAME") {
            image::RgbaImage::from_raw(f.width as u32, f.height as u32, f.rgba.clone()).unwrap().save(std::path::Path::new(&dir).join("gh5_2s.png")).unwrap();
        }
        let spread = f.rgba.chunks(4).map(|p| p[1]).fold((255u8, 0u8), |(lo, hi), v| (lo.min(v), hi.max(v)));
        assert!(spread.1 - spread.0 > 60, "Bild hat Inhalt: {spread:?}");
        // Sprünge vor und zurück
        for t in [s.info.duration * 0.7, 0.5, 0.0] {
            let f = s.frame_at(t + 1e-4, 2).unwrap();
            assert!((f.time - t).abs() < 0.5 / fps, "Sprung auf {t:.3} landet bei {:.3}", f.time);
        }
    }

    /// Ganzer Weg: Clip aus der GH5-Datei exportieren; im Ergebnis jedes Bild neu und Ton vorhanden.
    #[test]
    fn exports_h264_high_422_with_sound() {
        use crate::model::*;
        let Some(path) = crate::video::ts_tests_samples(&["mp4"]).into_iter().find(|p| p.to_string_lossy().contains("422")) else { return };
        let info = crate::video::probe(&path).expect("probe über den eigenen Decoder");
        let mut p = Project::default();
        let a = MediaAsset { path: path.to_string_lossy().into_owned(), name: "gh5".into(), duration: info.duration, has_video: true, has_audio: info.has_audio, width: info.width as f64, height: info.height as f64, fps: info.fps, ..Default::default() };
        let aid = a.id;
        p.assets.push(a);
        let mut c = crate::render::tests::clip(aid, 0.0, 2.0);
        c.source_in = 3.0;
        p.tracks[0].clips.push(c.clone());
        p.tracks[1].clips.push(Clip { part: ClipPart::Audio, ..c });
        (p.render_width, p.render_height, p.fps) = (480, 270, 24);
        let out = std::env::temp_dir().join("video-superbe-tests").join("gh5_export.mp4");
        crate::export::export(&p, &out, &crate::export::ExportOpts::from_project(&p), &mut |_| true).expect("Export");
        let mut d = crate::video::Decoder::open(&out).unwrap();
        d.step = 1;
        let (mut prev, mut dups, mut n) = (None::<Vec<u8>>, 0, 0);
        for i in 0..48 {
            let f = d.frame_at(i as f64 / 24.0).unwrap();
            if prev.as_ref().is_some_and(|q| mad(q, &f.rgba) < 0.05) {
                dups += 1;
            }
            n += 1;
            prev = Some(f.rgba.clone());
        }
        assert!(dups <= 1, "{n} Bilder, davon {dups} Wiederholungen");
        if info.has_audio {
            let mut ad = crate::audio::AudioDecoder::open(&out).unwrap();
            let s = ad.read(crate::audio::RATE / 2, crate::audio::RATE as usize / 2);
            let rms = (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
            assert!(rms > 0.001, "Ton im Export: rms {rms}");
        }
    }
}
