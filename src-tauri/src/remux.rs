//! 纯 Rust 视频格式转换（内置 MPEG-TS H.264+AAC → MP4 无损封装器，若系统已安装 `ffmpeg` 则优先使用以支持更多编码与容器）。

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;

fn silent_command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn has_ffmpeg() -> bool {
    silent_command("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn unique_converted_path(input: &Path, ext: &str) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("video");
    let first = parent.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for i in 1..=9999 {
        let candidate = parent.join(format!("{stem} ({i}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}-converted.{ext}"))
}

pub fn convert_video_file(input: &Path, target_ext: &str) -> Result<PathBuf, String> {
    let ext = target_ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if !matches!(ext.as_str(), "mp4" | "ts" | "mkv" | "mov") {
        return Err(format!("不支持的目标格式: {ext}"));
    }
    if !input.is_file() {
        return Err("源文件不存在或已被删除".into());
    }
    let current_ext = input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if current_ext == ext {
        return Ok(input.to_path_buf());
    }

    let output = unique_converted_path(input, &ext);
    if ext == "mp4" && is_mpeg_ts(input) {
        if remux_ts_to_mp4(input, &output).is_ok() {
            return Ok(output);
        }
        let _ = fs::remove_file(&output);
    }

    if has_ffmpeg() {
        if let Ok(()) = convert_with_ffmpeg(input, &output, &current_ext, &ext) {
            return Ok(output);
        }
        let _ = fs::remove_file(&output);
    }

    Err("当前环境未检测到 ffmpeg；内置纯 Rust 转换器支持将 TS 转换为 MP4，其他格式请安装 ffmpeg 后重试".into())
}

fn convert_with_ffmpeg(
    input: &Path,
    output: &Path,
    src_ext: &str,
    dst_ext: &str,
) -> Result<(), String> {
    let mut cmd = silent_command("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-c", "copy"]);
    if dst_ext == "mp4" || dst_ext == "mov" {
        cmd.args(["-movflags", "+faststart"]);
        if src_ext == "ts" {
            cmd.args(["-bsf:a", "aac_adtstoasc"]);
        }
    }
    cmd.arg(output);
    let out = cmd
        .output()
        .map_err(|e| format!("启动 ffmpeg 失败: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffmpeg 转换失败: {}", stderr.trim()));
    }
    let meta = fs::metadata(output).map_err(|e| format!("读取输出文件失败: {e}"))?;
    if meta.len() == 0 {
        return Err("ffmpeg 输出文件为空".into());
    }
    Ok(())
}

fn is_mpeg_ts(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ts"))
    {
        return true;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; TS_PACKET_SIZE * 2];
    f.read_exact(&mut buf).is_ok() && buf[0] == TS_SYNC_BYTE && buf[TS_PACKET_SIZE] == TS_SYNC_BYTE
}

/* ───────────────────────── MPEG-TS Demuxer ───────────────────────── */

struct PesSample {
    pts: i64,
    dts: i64,
    data: Vec<u8>,
}

struct TsDemuxer {
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video_pes: Vec<u8>,
    audio_pes: Vec<u8>,
    video_samples: Vec<PesSample>,
    audio_samples: Vec<PesSample>,
}

impl TsDemuxer {
    fn new() -> Self {
        Self {
            pmt_pid: None,
            video_pid: None,
            audio_pid: None,
            video_pes: Vec::new(),
            audio_pes: Vec::new(),
            video_samples: Vec::new(),
            audio_samples: Vec::new(),
        }
    }

    fn feed_packet(&mut self, pkt: &[u8]) {
        if pkt.len() != TS_PACKET_SIZE || pkt[0] != TS_SYNC_BYTE {
            return;
        }
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1f) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;
        if afc == 0 || afc == 2 {
            return;
        }
        let mut offset = 4;
        if afc == 3 {
            let afl = pkt[4] as usize;
            offset = 5 + afl;
        }
        if offset >= TS_PACKET_SIZE {
            return;
        }
        let payload = &pkt[offset..];

        if pid == 0x0000 {
            if pusi {
                self.parse_pat(payload);
            }
        } else if Some(pid) == self.pmt_pid {
            if pusi {
                self.parse_pmt(payload);
            }
        } else if Some(pid) == self.video_pid {
            if pusi && !self.video_pes.is_empty() {
                let buf = std::mem::take(&mut self.video_pes);
                if let Some(s) = parse_pes(&buf) {
                    self.video_samples.push(s);
                }
            }
            if pusi || !self.video_pes.is_empty() {
                self.video_pes.extend_from_slice(payload);
            }
        } else if Some(pid) == self.audio_pid {
            if pusi && !self.audio_pes.is_empty() {
                let buf = std::mem::take(&mut self.audio_pes);
                if let Some(s) = parse_pes(&buf) {
                    self.audio_samples.push(s);
                }
            }
            if pusi || !self.audio_pes.is_empty() {
                self.audio_pes.extend_from_slice(payload);
            }
        }
    }

    fn finish(&mut self) {
        if !self.video_pes.is_empty() {
            let buf = std::mem::take(&mut self.video_pes);
            if let Some(s) = parse_pes(&buf) {
                self.video_samples.push(s);
            }
        }
        if !self.audio_pes.is_empty() {
            let buf = std::mem::take(&mut self.audio_pes);
            if let Some(s) = parse_pes(&buf) {
                self.audio_samples.push(s);
            }
        }
    }

    fn parse_pat(&mut self, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let ptr = payload[0] as usize;
        let sec_start = 1 + ptr;
        if sec_start + 8 > payload.len() || payload[sec_start] != 0x00 {
            return;
        }
        let sec_len = (((payload[sec_start + 1] & 0x0f) as usize) << 8) | (payload[sec_start + 2] as usize);
        let end = (sec_start + 3 + sec_len).saturating_sub(4).min(payload.len());
        let mut i = sec_start + 8;
        while i + 4 <= end {
            let prog_num = u16::from_be_bytes([payload[i], payload[i + 1]]);
            let pid = (((payload[i + 2] & 0x1f) as u16) << 8) | (payload[i + 3] as u16);
            if prog_num != 0 {
                self.pmt_pid = Some(pid);
                break;
            }
            i += 4;
        }
    }

    fn parse_pmt(&mut self, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let ptr = payload[0] as usize;
        let sec_start = 1 + ptr;
        if sec_start + 12 > payload.len() || payload[sec_start] != 0x02 {
            return;
        }
        let sec_len = (((payload[sec_start + 1] & 0x0f) as usize) << 8) | (payload[sec_start + 2] as usize);
        let end = (sec_start + 3 + sec_len).saturating_sub(4).min(payload.len());
        let prog_info_len =
            (((payload[sec_start + 10] & 0x0f) as usize) << 8) | (payload[sec_start + 11] as usize);
        let mut i = sec_start + 12 + prog_info_len;
        while i + 5 <= end {
            let stream_type = payload[i];
            let es_pid = (((payload[i + 1] & 0x1f) as u16) << 8) | (payload[i + 2] as u16);
            let es_info_len =
                (((payload[i + 3] & 0x0f) as usize) << 8) | (payload[i + 4] as usize);
            if stream_type == 0x1b && self.video_pid.is_none() {
                self.video_pid = Some(es_pid);
            } else if stream_type == 0x0f && self.audio_pid.is_none() {
                self.audio_pid = Some(es_pid);
            }
            i += 5 + es_info_len;
        }
    }
}

fn parse_pes_ts(b: &[u8]) -> i64 {
    ((b[0] as i64 & 0x0e) << 29)
        | ((b[1] as i64) << 22)
        | (((b[2] as i64) & 0xfe) << 14)
        | ((b[3] as i64) << 7)
        | (((b[4] as i64) & 0xfe) >> 1)
}

fn parse_pes(buf: &[u8]) -> Option<PesSample> {
    if buf.len() < 9 || buf[0] != 0x00 || buf[1] != 0x00 || buf[2] != 0x01 {
        return None;
    }
    let pts_dts_flags = (buf[7] >> 6) & 0x03;
    let hdr_len = buf[8] as usize;
    let data_start = 9 + hdr_len;
    if data_start > buf.len() {
        return None;
    }
    let mut pts = 0i64;
    let mut dts = 0i64;
    if pts_dts_flags == 2 && buf.len() >= 14 {
        pts = parse_pes_ts(&buf[9..14]);
        dts = pts;
    } else if pts_dts_flags == 3 && buf.len() >= 19 {
        pts = parse_pes_ts(&buf[9..14]);
        dts = parse_pes_ts(&buf[14..19]);
    }
    Some(PesSample {
        pts,
        dts,
        data: buf[data_start..].to_vec(),
    })
}

/* ───────────────────────── H.264 & AAC Parsers ───────────────────────── */

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0;
    let mut start: Option<usize> = None;
    while i < data.len() {
        let sc_len = if i + 3 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            Some(4)
        } else if i + 2 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            Some(3)
        } else {
            None
        };
        if let Some(len) = sc_len {
            if let Some(s) = start {
                if i > s {
                    nalus.push(&data[s..i]);
                }
            }
            i += len;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if data.len() > s {
            nalus.push(&data[s..]);
        }
    }
    nalus
}

struct VideoFrame {
    dts: i64,
    pts: i64,
    keyframe: bool,
    avcc: Vec<u8>,
}

struct AudioFrame {
    pts: i64,
    raw: Vec<u8>,
}

const AAC_SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

fn extract_adts_frames(samples: &[PesSample]) -> (Option<[u8; 2]>, u32, u16, Vec<AudioFrame>) {
    let mut asc: Option<[u8; 2]> = None;
    let mut sample_rate = 44100u32;
    let mut channels = 2u16;
    let mut frames = Vec::new();

    for s in samples {
        let d = &s.data;
        let mut i = 0;
        let mut frame_idx = 0i64;
        while i + 7 <= d.len() {
            if d[i] == 0xff && (d[i + 1] & 0xf0) == 0xf0 {
                let protection_absent = (d[i + 1] & 0x01) != 0;
                let profile = ((d[i + 2] >> 6) & 0x03) + 1;
                let freq_idx = (d[i + 2] >> 2) & 0x0f;
                let chan_cfg = ((d[i + 2] & 0x01) << 2) | ((d[i + 3] >> 6) & 0x03);
                let frame_len = (((d[i + 3] & 0x03) as usize) << 11)
                    | ((d[i + 4] as usize) << 3)
                    | ((d[i + 5] as usize) >> 5);
                let hdr_len = if protection_absent { 7 } else { 9 };
                if frame_len >= hdr_len && i + frame_len <= d.len() {
                    if asc.is_none() && (freq_idx as usize) < AAC_SAMPLE_RATES.len() {
                        sample_rate = AAC_SAMPLE_RATES[freq_idx as usize];
                        channels = if chan_cfg == 0 { 2 } else { chan_cfg as u16 };
                        let b0 = (profile << 3) | (freq_idx >> 1);
                        let b1 = ((freq_idx & 0x01) << 7) | (chan_cfg << 3);
                        asc = Some([b0, b1]);
                    }
                    let frame_dur_90k = (1024i64 * 90000) / (sample_rate.max(8000) as i64);
                    frames.push(AudioFrame {
                        pts: s.pts + frame_idx * frame_dur_90k,
                        raw: d[i + hdr_len..i + frame_len].to_vec(),
                    });
                    frame_idx += 1;
                    i += frame_len;
                    continue;
                }
            }
            i += 1;
        }
    }
    (asc, sample_rate, channels, frames)
}

/* ───────────────────────── Minimal SPS Dimensions ───────────────────────── */

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }
    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        let b = *self.data.get(byte_idx)?;
        self.bit_pos += 1;
        Some(((b >> bit_idx) & 1) as u32)
    }
    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.read_bit()?;
        }
        Some(v)
    }
    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let suffix = self.read_bits(zeros)?;
        Some((1 << zeros) - 1 + suffix)
    }
    fn read_se(&mut self) -> Option<i32> {
        let v = self.read_ue()?;
        let val = ((v + 1) / 2) as i32;
        Some(if v % 2 == 0 { -val } else { val })
    }
}

fn remove_emulation_prevention(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut i = 0;
    while i < nal.len() {
        if i + 2 < nal.len() && nal[i] == 0 && nal[i + 1] == 0 && nal[i + 2] == 3 {
            out.push(0);
            out.push(0);
            i += 3;
        } else {
            out.push(nal[i]);
            i += 1;
        }
    }
    out
}

fn parse_sps_dimensions(sps: &[u8]) -> Option<(u32, u32)> {
    let rbsp = remove_emulation_prevention(sps);
    if rbsp.len() < 4 {
        return None;
    }
    let mut br = BitReader::new(&rbsp[1..]);
    let profile_idc = br.read_bits(8)?;
    br.read_bits(16)?;
    br.read_ue()?;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128) {
        let chroma = br.read_ue()?;
        if chroma == 3 {
            br.read_bit()?;
        }
        br.read_ue()?;
        br.read_ue()?;
        br.read_bit()?;
        if br.read_bit()? == 1 {
            let count = if chroma != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last = 8i32;
                    let mut next = 8i32;
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + br.read_se()?) & 0xff;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    br.read_ue()?;
    let poc_type = br.read_ue()?;
    if poc_type == 0 {
        br.read_ue()?;
    } else if poc_type == 1 {
        br.read_bit()?;
        br.read_se()?;
        br.read_se()?;
        let n = br.read_ue()?;
        for _ in 0..n {
            br.read_se()?;
        }
    }
    br.read_ue()?;
    br.read_bit()?;
    let width_mbs = br.read_ue()? + 1;
    let height_map_units = br.read_ue()? + 1;
    let frame_mbs_only = br.read_bit()?;
    if frame_mbs_only == 0 {
        br.read_bit()?;
    }
    br.read_bit()?;
    let mut crop = [0u32; 4];
    if br.read_bit()? == 1 {
        for c in &mut crop {
            *c = br.read_ue()?;
        }
    }
    let w = width_mbs * 16 - (crop[0] + crop[1]) * 2;
    let h = (2 - frame_mbs_only) * height_map_units * 16 - (crop[2] + crop[3]) * 2;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

/* ───────────────────────── MP4 Box Writer ───────────────────────── */

fn box_bytes(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn full_box(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(4 + payload.len());
    p.push(version);
    p.extend_from_slice(&flags.to_be_bytes()[1..4]);
    p.extend_from_slice(payload);
    box_bytes(fourcc, &p)
}

fn build_stbl_video(
    sps: &[u8],
    pps: &[u8],
    width: u32,
    height: u32,
    frames: &[VideoFrame],
    offsets: &[u64],
) -> Vec<u8> {
    let mut avcc = Vec::new();
    avcc.push(1);
    avcc.push(*sps.get(1).unwrap_or(&0x64));
    avcc.push(*sps.get(2).unwrap_or(&0x00));
    avcc.push(*sps.get(3).unwrap_or(&0x1f));
    avcc.push(0xff);
    avcc.push(0xe1);
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    let avcc_box = box_bytes(b"avcC", &avcc);

    let mut avc1 = Vec::new();
    avc1.extend_from_slice(&[0u8; 6]);
    avc1.extend_from_slice(&1u16.to_be_bytes());
    avc1.extend_from_slice(&[0u8; 16]);
    avc1.extend_from_slice(&(width as u16).to_be_bytes());
    avc1.extend_from_slice(&(height as u16).to_be_bytes());
    avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    avc1.extend_from_slice(&0u32.to_be_bytes());
    avc1.extend_from_slice(&1u16.to_be_bytes());
    avc1.extend_from_slice(&[0u8; 32]);
    avc1.extend_from_slice(&0x0018u16.to_be_bytes());
    avc1.extend_from_slice(&0xffffu16.to_be_bytes());
    avc1.extend_from_slice(&avcc_box);
    let avc1_box = box_bytes(b"avc1", &avc1);

    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&avc1_box);
    let stsd = full_box(b"stsd", 0, 0, &stsd_p);

    // stts
    let mut stts_entries: Vec<(u32, u32)> = Vec::new();
    for i in 0..frames.len() {
        let dur = if i + 1 < frames.len() {
            (frames[i + 1].dts - frames[i].dts).clamp(1, 90000) as u32
        } else if let Some(last) = stts_entries.last() {
            last.1
        } else {
            3000
        };
        if let Some(last) = stts_entries.last_mut() {
            if last.1 == dur {
                last.0 += 1;
                continue;
            }
        }
        stts_entries.push((1, dur));
    }
    let mut stts_p = Vec::new();
    stts_p.extend_from_slice(&(stts_entries.len() as u32).to_be_bytes());
    for (cnt, dur) in stts_entries {
        stts_p.extend_from_slice(&cnt.to_be_bytes());
        stts_p.extend_from_slice(&dur.to_be_bytes());
    }
    let stts = full_box(b"stts", 0, 0, &stts_p);

    // ctts if any pts != dts
    let has_cts = frames.iter().any(|f| f.pts != f.dts);
    let ctts = if has_cts {
        let mut entries: Vec<(u32, i32)> = Vec::new();
        for f in frames {
            let off = (f.pts - f.dts) as i32;
            if let Some(last) = entries.last_mut() {
                if last.1 == off {
                    last.0 += 1;
                    continue;
                }
            }
            entries.push((1, off));
        }
        let mut p = Vec::new();
        p.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (cnt, off) in entries {
            p.extend_from_slice(&cnt.to_be_bytes());
            p.extend_from_slice(&off.to_be_bytes());
        }
        Some(full_box(b"ctts", 1, 0, &p))
    } else {
        None
    };

    // stss
    let keys: Vec<u32> = frames
        .iter()
        .enumerate()
        .filter_map(|(idx, f)| f.keyframe.then_some((idx + 1) as u32))
        .collect();
    let mut stss_p = Vec::new();
    stss_p.extend_from_slice(&(keys.len() as u32).to_be_bytes());
    for k in keys {
        stss_p.extend_from_slice(&k.to_be_bytes());
    }
    let stss = full_box(b"stss", 0, 0, &stss_p);

    // stsc (1 chunk = 1 sample)
    let mut stsc_p = Vec::new();
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    let stsc = full_box(b"stsc", 0, 0, &stsc_p);

    // stsz
    let mut stsz_p = Vec::new();
    stsz_p.extend_from_slice(&0u32.to_be_bytes());
    stsz_p.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    for f in frames {
        stsz_p.extend_from_slice(&(f.avcc.len() as u32).to_be_bytes());
    }
    let stsz = full_box(b"stsz", 0, 0, &stsz_p);

    // co64
    let mut co64_p = Vec::new();
    co64_p.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
    for off in offsets {
        co64_p.extend_from_slice(&off.to_be_bytes());
    }
    let co64 = full_box(b"co64", 0, 0, &co64_p);

    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&stsd);
    stbl_p.extend_from_slice(&stts);
    if let Some(c) = ctts {
        stbl_p.extend_from_slice(&c);
    }
    stbl_p.extend_from_slice(&stss);
    stbl_p.extend_from_slice(&stsc);
    stbl_p.extend_from_slice(&stsz);
    stbl_p.extend_from_slice(&co64);
    box_bytes(b"stbl", &stbl_p)
}

fn build_stbl_audio(
    asc: [u8; 2],
    sample_rate: u32,
    channels: u16,
    frames: &[AudioFrame],
    offsets: &[u64],
) -> Vec<u8> {
    let mut esds_p = Vec::new();
    // ES_Descriptor (tag 0x03)
    esds_p.extend_from_slice(&[0x03, 25, 0x00, 0x01, 0x00]);
    // DecoderConfigDescriptor (tag 0x04)
    esds_p.extend_from_slice(&[0x04, 17, 0x40, 0x15, 0x00, 0x00, 0x00]);
    esds_p.extend_from_slice(&128000u32.to_be_bytes());
    esds_p.extend_from_slice(&128000u32.to_be_bytes());
    // DecoderSpecificInfo (tag 0x05)
    esds_p.extend_from_slice(&[0x05, 2, asc[0], asc[1]]);
    // SLConfigDescriptor (tag 0x06)
    esds_p.extend_from_slice(&[0x06, 1, 0x02]);
    let esds = full_box(b"esds", 0, 0, &esds_p);

    let mut mp4a = Vec::new();
    mp4a.extend_from_slice(&[0u8; 6]);
    mp4a.extend_from_slice(&1u16.to_be_bytes());
    mp4a.extend_from_slice(&[0u8; 8]);
    mp4a.extend_from_slice(&channels.to_be_bytes());
    mp4a.extend_from_slice(&16u16.to_be_bytes());
    mp4a.extend_from_slice(&[0u8; 4]);
    mp4a.extend_from_slice(&((sample_rate as u32) << 16).to_be_bytes());
    mp4a.extend_from_slice(&esds);
    let mp4a_box = box_bytes(b"mp4a", &mp4a);

    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&mp4a_box);
    let stsd = full_box(b"stsd", 0, 0, &stsd_p);

    let mut stts_p = Vec::new();
    stts_p.extend_from_slice(&1u32.to_be_bytes());
    stts_p.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    stts_p.extend_from_slice(&1024u32.to_be_bytes());
    let stts = full_box(b"stts", 0, 0, &stts_p);

    let mut stsc_p = Vec::new();
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    let stsc = full_box(b"stsc", 0, 0, &stsc_p);

    let mut stsz_p = Vec::new();
    stsz_p.extend_from_slice(&0u32.to_be_bytes());
    stsz_p.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    for f in frames {
        stsz_p.extend_from_slice(&(f.raw.len() as u32).to_be_bytes());
    }
    let stsz = full_box(b"stsz", 0, 0, &stsz_p);

    let mut co64_p = Vec::new();
    co64_p.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
    for off in offsets {
        co64_p.extend_from_slice(&off.to_be_bytes());
    }
    let co64 = full_box(b"co64", 0, 0, &co64_p);

    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&stsd);
    stbl_p.extend_from_slice(&stts);
    stbl_p.extend_from_slice(&stsc);
    stbl_p.extend_from_slice(&stsz);
    stbl_p.extend_from_slice(&co64);
    box_bytes(b"stbl", &stbl_p)
}

fn build_trak(
    track_id: u32,
    timescale: u32,
    duration: u64,
    width: u32,
    height: u32,
    is_video: bool,
    stbl: Vec<u8>,
) -> Vec<u8> {
    let mut tkhd_p = Vec::new();
    tkhd_p.extend_from_slice(&0u64.to_be_bytes()); // creation, modification (v1)
    tkhd_p.extend_from_slice(&0u64.to_be_bytes());
    tkhd_p.extend_from_slice(&track_id.to_be_bytes());
    tkhd_p.extend_from_slice(&0u32.to_be_bytes());
    tkhd_p.extend_from_slice(&duration.to_be_bytes());
    tkhd_p.extend_from_slice(&[0u8; 8]);
    tkhd_p.extend_from_slice(&0u16.to_be_bytes());
    tkhd_p.extend_from_slice(&0u16.to_be_bytes());
    tkhd_p.extend_from_slice(&(if is_video { 0u16 } else { 0x0100u16 }).to_be_bytes());
    tkhd_p.extend_from_slice(&0u16.to_be_bytes());
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tkhd_p.extend_from_slice(&v.to_be_bytes());
    }
    tkhd_p.extend_from_slice(&((if is_video { width } else { 0 }) << 16).to_be_bytes());
    tkhd_p.extend_from_slice(&((if is_video { height } else { 0 }) << 16).to_be_bytes());
    let tkhd = full_box(b"tkhd", 1, 3, &tkhd_p);

    let mut mdhd_p = Vec::new();
    mdhd_p.extend_from_slice(&0u64.to_be_bytes());
    mdhd_p.extend_from_slice(&0u64.to_be_bytes());
    mdhd_p.extend_from_slice(&timescale.to_be_bytes());
    mdhd_p.extend_from_slice(&duration.to_be_bytes());
    mdhd_p.extend_from_slice(&0x55c4u16.to_be_bytes());
    mdhd_p.extend_from_slice(&0u16.to_be_bytes());
    let mdhd = full_box(b"mdhd", 1, 0, &mdhd_p);

    let mut hdlr_p = Vec::new();
    hdlr_p.extend_from_slice(&0u32.to_be_bytes());
    hdlr_p.extend_from_slice(if is_video { b"vide" } else { b"soun" });
    hdlr_p.extend_from_slice(&[0u8; 12]);
    hdlr_p.extend_from_slice(if is_video { b"VideoHandler\0" } else { b"SoundHandler\0" });
    let hdlr = full_box(b"hdlr", 0, 0, &hdlr_p);

    let media_hdr = if is_video {
        full_box(b"vmhd", 0, 1, &[0u8; 8])
    } else {
        full_box(b"smhd", 0, 0, &[0u8; 4])
    };
    let url_box = full_box(b"url ", 0, 1, &[]);
    let mut dref_p = Vec::new();
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url_box);
    let dref = full_box(b"dref", 0, 0, &dref_p);
    let dinf = box_bytes(b"dinf", &dref);

    let mut minf_p = Vec::new();
    minf_p.extend_from_slice(&media_hdr);
    minf_p.extend_from_slice(&dinf);
    minf_p.extend_from_slice(&stbl);
    let minf = box_bytes(b"minf", &minf_p);

    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd);
    mdia_p.extend_from_slice(&hdlr);
    mdia_p.extend_from_slice(&minf);
    let mdia = box_bytes(b"mdia", &mdia_p);

    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&mdia);
    box_bytes(b"trak", &trak_p)
}

fn build_moov(
    duration_90k: u64,
    next_track_id: u32,
    traks: Vec<Vec<u8>>,
) -> Vec<u8> {
    let mut mvhd_p = Vec::new();
    mvhd_p.extend_from_slice(&0u64.to_be_bytes());
    mvhd_p.extend_from_slice(&0u64.to_be_bytes());
    mvhd_p.extend_from_slice(&90000u32.to_be_bytes());
    mvhd_p.extend_from_slice(&duration_90k.to_be_bytes());
    mvhd_p.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    mvhd_p.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd_p.extend_from_slice(&[0u8; 10]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        mvhd_p.extend_from_slice(&v.to_be_bytes());
    }
    mvhd_p.extend_from_slice(&[0u8; 24]);
    mvhd_p.extend_from_slice(&next_track_id.to_be_bytes());
    let mvhd = full_box(b"mvhd", 1, 0, &mvhd_p);

    let mut moov_p = Vec::new();
    moov_p.extend_from_slice(&mvhd);
    for t in traks {
        moov_p.extend_from_slice(&t);
    }
    box_bytes(b"moov", &moov_p)
}

pub fn remux_ts_to_mp4(input: &Path, output: &Path) -> Result<(), String> {
    let bytes = fs::read(input).map_err(|e| format!("读取 TS 文件失败: {e}"))?;
    let mut demux = TsDemuxer::new();
    let mut pos = 0usize;
    while pos + TS_PACKET_SIZE <= bytes.len() {
        if bytes[pos] != TS_SYNC_BYTE {
            pos += 1;
            continue;
        }
        demux.feed_packet(&bytes[pos..pos + TS_PACKET_SIZE]);
        pos += TS_PACKET_SIZE;
    }
    demux.finish();

    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut vframes: Vec<VideoFrame> = Vec::with_capacity(demux.video_samples.len());
    for sample in &demux.video_samples {
        let mut avcc = Vec::new();
        let mut keyframe = false;
        for nal in split_annex_b(&sample.data) {
            if nal.is_empty() {
                continue;
            }
            let nal_type = nal[0] & 0x1f;
            if nal_type == 7 {
                sps = Some(nal.to_vec());
            } else if nal_type == 8 {
                pps = Some(nal.to_vec());
            } else if matches!(nal_type, 1..=5) {
                if nal_type == 5 {
                    keyframe = true;
                }
                avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                avcc.extend_from_slice(nal);
            }
        }
        if !avcc.is_empty() {
            vframes.push(VideoFrame {
                dts: sample.dts,
                pts: sample.pts,
                keyframe,
                avcc,
            });
        }
    }

    let sps = sps.ok_or("未找到 H.264 视频序列参数集 (SPS)，非 H.264 流请安装 ffmpeg 进行转换")?;
    let pps = pps.ok_or("未找到 H.264 图像参数集 (PPS)")?;
    if vframes.is_empty() {
        return Err("TS 文件中未解析到有效视频帧".into());
    }
    let (width, height) = parse_sps_dimensions(&sps).unwrap_or((1280, 720));

    let (asc_opt, sample_rate, channels, aframes) = extract_adts_frames(&demux.audio_samples);
    let has_audio = asc_opt.is_some() && !aframes.is_empty();

    let v_dur_90k = if vframes.len() >= 2 {
        (vframes.last().unwrap().dts - vframes[0].dts).max(3000) as u64 + 3000
    } else {
        3000
    };
    let a_dur_samples = (aframes.len() as u64) * 1024;
    let total_dur_90k = if has_audio {
        v_dur_90k.max((a_dur_samples * 90000) / (sample_rate.max(8000) as u64))
    } else {
        v_dur_90k
    };

    let mut ftyp_p = Vec::new();
    ftyp_p.extend_from_slice(b"isom");
    ftyp_p.extend_from_slice(&512u32.to_be_bytes());
    ftyp_p.extend_from_slice(b"isomiso2avc1mp41");
    let ftyp = box_bytes(b"ftyp", &ftyp_p);

    // First pass with dummy offsets to calculate exact moov size (faststart)
    let dummy_v_off = vec![0u64; vframes.len()];
    let dummy_a_off = vec![0u64; aframes.len()];
    let mut dummy_traks = vec![build_trak(
        1,
        90000,
        v_dur_90k,
        width,
        height,
        true,
        build_stbl_video(&sps, &pps, width, height, &vframes, &dummy_v_off),
    )];
    if let Some(asc) = asc_opt.filter(|_| has_audio) {
        dummy_traks.push(build_trak(
            2,
            sample_rate,
            a_dur_samples,
            0,
            0,
            false,
            build_stbl_audio(asc, sample_rate, channels, &aframes, &dummy_a_off),
        ));
    }
    let dummy_moov = build_moov(total_dur_90k, if has_audio { 3 } else { 2 }, dummy_traks);
    let mdat_payload_start = (ftyp.len() + dummy_moov.len() + 8) as u64;

    let mut cursor = mdat_payload_start;
    let mut v_offsets = Vec::with_capacity(vframes.len());
    for f in &vframes {
        v_offsets.push(cursor);
        cursor += f.avcc.len() as u64;
    }
    let mut a_offsets = Vec::with_capacity(aframes.len());
    if has_audio {
        for f in &aframes {
            a_offsets.push(cursor);
            cursor += f.raw.len() as u64;
        }
    }
    let mdat_size = cursor - mdat_payload_start + 8;

    let mut traks = vec![build_trak(
        1,
        90000,
        v_dur_90k,
        width,
        height,
        true,
        build_stbl_video(&sps, &pps, width, height, &vframes, &v_offsets),
    )];
    if let Some(asc) = asc_opt.filter(|_| has_audio) {
        traks.push(build_trak(
            2,
            sample_rate,
            a_dur_samples,
            0,
            0,
            false,
            build_stbl_audio(asc, sample_rate, channels, &aframes, &a_offsets),
        ));
    }
    let moov = build_moov(total_dur_90k, if has_audio { 3 } else { 2 }, traks);

    let out_file = File::create(output).map_err(|e| format!("创建 MP4 文件失败: {e}"))?;
    let mut writer = BufWriter::new(out_file);
    writer.write_all(&ftyp).map_err(|e| format!("写入 MP4 头失败: {e}"))?;
    writer.write_all(&moov).map_err(|e| format!("写入 MP4 索引失败: {e}"))?;
    writer
        .write_all(&(mdat_size as u32).to_be_bytes())
        .map_err(|e| format!("写入 MP4 数据头失败: {e}"))?;
    writer.write_all(b"mdat").map_err(|e| format!("写入 MP4 数据头失败: {e}"))?;
    for f in &vframes {
        writer.write_all(&f.avcc).map_err(|e| format!("写入视频帧失败: {e}"))?;
    }
    if has_audio {
        for f in &aframes {
            writer.write_all(&f.raw).map_err(|e| format!("写入音频帧失败: {e}"))?;
        }
    }
    writer.flush().map_err(|e| format!("刷新 MP4 文件失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_demux_and_mp4_mux_smoke() {
        // Minimal Annex-B SPS + PPS + IDR
        let sps = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e, 0x9a, 0x74, 0x05, 0x01, 0xed, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x01, 0xe0, 0x78, 0xc1, 0x95];
        let pps = [0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80];
        let idr = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21];
        let mut pes = vec![0x00, 0x00, 0x01, 0xe0, 0x00, 0x00, 0x80, 0x80, 0x05, 0x21, 0x00, 0x01, 0x00, 0x01];
        pes.extend_from_slice(&sps);
        pes.extend_from_slice(&pps);
        pes.extend_from_slice(&idr);

        let mut ts = Vec::new();
        // PAT packet (PID 0 -> PMT PID 0x1000)
        let mut pat = [0xffu8; TS_PACKET_SIZE];
        pat[0] = 0x47; pat[1] = 0x40; pat[2] = 0x00; pat[3] = 0x10; pat[4] = 0x00;
        let pat_sec = [0x00, 0xb0, 0x0d, 0x00, 0x01, 0xc1, 0x00, 0x00, 0x00, 0x01, 0xf0, 0x00, 0x2a, 0xb1, 0x04, 0xb2];
        pat[5..5 + pat_sec.len()].copy_from_slice(&pat_sec);
        ts.extend_from_slice(&pat);

        // PMT packet (PID 0x1000 -> video PID 0x0100 stream_type 0x1b)
        let mut pmt = [0xffu8; TS_PACKET_SIZE];
        pmt[0] = 0x47; pmt[1] = 0x50; pmt[2] = 0x00; pmt[3] = 0x10; pmt[4] = 0x00;
        let pmt_sec = [0x02, 0xb0, 0x12, 0x00, 0x01, 0xc1, 0x00, 0x00, 0xe1, 0x00, 0xf0, 0x00, 0x1b, 0xe1, 0x00, 0xf0, 0x00, 0x00, 0x00, 0x00, 0x00];
        pmt[5..5 + pmt_sec.len()].copy_from_slice(&pmt_sec);
        ts.extend_from_slice(&pmt);

        // Video PES packet (PID 0x0100)
        let mut vp = [0xffu8; TS_PACKET_SIZE];
        vp[0] = 0x47; vp[1] = 0x41; vp[2] = 0x00; vp[3] = 0x10;
        vp[4..4 + pes.len()].copy_from_slice(&pes);
        ts.extend_from_slice(&vp);

        let dir = std::env::temp_dir().join(format!("hghubx_remux_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let in_path = dir.join("sample.ts");
        let out_path = dir.join("sample.mp4");
        fs::write(&in_path, &ts).unwrap();

        remux_ts_to_mp4(&in_path, &out_path).unwrap();
        let mp4 = fs::read(&out_path).unwrap();
        assert!(mp4.windows(4).any(|w| w == b"ftyp"));
        assert!(mp4.windows(4).any(|w| w == b"moov"));
        assert!(mp4.windows(4).any(|w| w == b"mdat"));
        let _ = fs::remove_dir_all(&dir);
    }
}
