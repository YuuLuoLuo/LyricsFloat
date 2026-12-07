//! 音频可视化：WASAPI loopback 采集系统输出，压成 N 段能量推给词板。
//!
//! 只做两件事：把"现在的声音"变成一组 0~255 的数（波形包络或频谱），
//! 以及算一个总电平给背景律动用。前端负责画。
//!
//! 设计约束（都是踩过的坑）：
//! - 只有真正开启某个可视化时才建采集流，关掉立刻释放设备；不开就等于没有这个模块。
//! - 设备被拔掉/切到独占模式时不能反复重试刷日志，退避 3 秒再试一次。
//! - 游戏模式下按设置暂停；暂停时线程睡 200ms，不占 CPU。

use serde::{Deserialize, Serialize};
use tauri::Emitter;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// 前端下发的可视化配置。段数、形态变了不需要重建采集流，下一帧就生效。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VizConfig {
    /// 有任何一项可视化开着就是 true
    pub enabled: bool,
    /// 游戏模式下暂停（由用户在游戏模式页决定）
    pub pause_in_game: bool,
    /// 段数 24~96
    pub bands: u32,
    /// true = 频谱（低频在左），false = 波形包络
    pub spectrum: bool,
    /// true = 柔和（释放更慢）
    pub soft: bool,
}

impl Default for VizConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            pause_in_game: false,
            bands: 48,
            spectrum: false,
            soft: true,
        }
    }
}

/// 一帧数据：`b` 是 N 段能量（0~255），`lv` 是总电平，给律动用。
#[derive(Clone, Serialize)]
struct VizFrame {
    b: Vec<u8>,
    lv: u8,
}

static CFG: Mutex<Option<VizConfig>> = Mutex::new(None);
static WANT: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

fn cfg() -> VizConfig {
    CFG.lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

/// 当前该不该产生数据：没开、或者游戏模式下要求暂停，都算不该。
fn paused() -> bool {
    let c = cfg();
    if !c.enabled {
        return true;
    }
    c.pause_in_game && crate::game::game_is_on()
}

/// 前端每次改设置都会调用一次。第一次 enabled=true 时起线程，之后只更新配置。
#[tauri::command]
pub fn viz_configure(app: tauri::AppHandle, cfg: VizConfig) {
    let on = cfg.enabled;
    if let Ok(mut g) = CFG.lock() {
        *g = Some(cfg);
    }
    WANT.store(on, Ordering::Relaxed);
    if on && !STARTED.swap(true, Ordering::SeqCst) {
        std::thread::spawn(move || worker(app));
    }
}

fn worker(app: tauri::AppHandle) {
    loop {
        if !WANT.load(Ordering::Relaxed) {
            STARTED.store(false, Ordering::SeqCst);
            crate::logbuf::info("音频可视化：已停止，采集流已释放");
            return;
        }
        if paused() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        }
        if let Err(e) = capture(&app) {
            crate::logbuf::warn(&format!("音频可视化：采集中断（{e}），3 秒后重试"));
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
    }
}

/// 打开默认输出设备的 loopback，一直读到 WANT 变 false 或设备出错。
#[cfg(windows)]
fn capture(app: &tauri::AppHandle) -> Result<(), String> {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumr: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let dev = enumr
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| e.to_string())?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
        // 共享模式下设备混音格式一定是 float32，直接按 f32 读，省掉格式分支。
        let fmt = client.GetMixFormat().map_err(|e| e.to_string())?;
        let ch = (*fmt).nChannels.max(1) as usize;
        let rate = (*fmt).nSamplesPerSec.max(8000) as f32;
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                10_000_000,
                0,
                fmt,
                None,
            )
            .map_err(|e| e.to_string())?;

        let ev = CreateEventW(None, false, false, None).map_err(|e| e.to_string())?;
        client.SetEventHandle(ev).map_err(|e| e.to_string())?;
        let cap: IAudioCaptureClient = client.GetService().map_err(|e| e.to_string())?;
        client.Start().map_err(|e| e.to_string())?;

        crate::logbuf::info(&format!(
            "音频可视化：开始采集（{}Hz / {} 声道）",
            rate as u32, ch
        ));

        // 记住当前采集的是哪个设备：用户切到耳机/HDMI 之后，旧设备的 loopback 会一直
        // 读不到数据（AUDCLNT_E_DEVICE_INVALIDATED），画面就"卡死没反应"。定期比对默认
        // 设备 ID，变了就退出让 worker 重新打开。
        let my_id = device_id(&dev);
        let mut last_dev_check = std::time::Instant::now();
        let mut err_streak = 0u32;
        let mut dead: Option<&str> = None;

        // 只保留最近 4096 个单声道采样，够 2048 点 FFT 用
        let mut buf: Vec<f32> = Vec::with_capacity(8192);
        let mut last_emit = std::time::Instant::now();
        let mut peak_seen = 0.02f32;
        // 慢速平均能量（律动的参考值，τ≈3 秒）
        let mut avg_level = 0.05f32;
        let mut smooth: Vec<f32> = Vec::new();

        'open: loop {
            if !WANT.load(Ordering::Relaxed) {
                break;
            }
            if paused() {
                break;
            }
            // 100ms 超时：没声音时 loopback 不产生事件，靠超时回去检查开关
            let _ = WaitForSingleObject(ev, 100);

            // 每 2 秒看一次默认输出设备有没有被换掉
            if last_dev_check.elapsed().as_secs() >= 2 {
                last_dev_check = std::time::Instant::now();
                if let Ok(cur) = enumr.GetDefaultAudioEndpoint(eRender, eConsole) {
                    let id = device_id(&cur);
                    if !id.is_empty() && id != my_id {
                        crate::logbuf::info("音频可视化：默认输出设备已切换，重新打开采集流");
                        break;
                    }
                }
            }

            loop {
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                let hr = cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None);
                if hr.is_err() {
                    // 设备被拔掉 / 切成独占时这里会连续失败，别一直空转
                    err_streak += 1;
                    if err_streak >= 20 {
                        dead = Some("采集流已失效");
                        break 'open;
                    }
                    break;
                }
                err_streak = 0;
                if frames == 0 || data.is_null() {
                    let _ = cap.ReleaseBuffer(frames);
                    break;
                }
                let n = frames as usize * ch;
                let src = std::slice::from_raw_parts(data as *const f32, n);
                // 多声道混成单声道
                for f in src.chunks_exact(ch) {
                    let s: f32 = f.iter().sum::<f32>() / ch as f32;
                    buf.push(s);
                }
                let _ = cap.ReleaseBuffer(frames);
                if buf.len() > 8192 {
                    let cut = buf.len() - 8192;
                    buf.drain(0..cut);
                }
            }

            // 30fps 封顶：事件可能比这更密
            if last_emit.elapsed().as_millis() < 33 {
                continue;
            }
            last_emit = std::time::Instant::now();
            if buf.len() < 1024 {
                continue;
            }
            let c = cfg();
            let bands = c.bands.clamp(16, 96) as usize;
            let mut out = if c.spectrum {
                spectrum_bands(&buf, bands, rate)
            } else {
                wave_bands(&buf, bands)
            };

            // 平滑：上升快、下降慢，看着不抖
            if smooth.len() != out.len() {
                smooth = out.clone();
            }
            let rel = if c.soft { 0.16 } else { 0.34 };
            for i in 0..out.len() {
                let prev = smooth[i];
                smooth[i] = if out[i] > prev {
                    prev + (out[i] - prev) * 0.55
                } else {
                    prev + (out[i] - prev) * rel
                };
                out[i] = smooth[i];
            }

            // 自适应参考峰值：小音量也能看出起伏，又不至于噪声满格
            let raw_peak = out.iter().cloned().fold(0.0f32, f32::max);
            peak_seen = (peak_seen * 0.995).max(raw_peak).max(0.02);
            let gain = (1.0 / peak_seen).min(8.0);

            // 律动电平：**用"当前能量 / 慢速平均能量"的比值**。
            //
            // 以前是 `max(段) × sqrt(mean)`，增益一归一化，最响的那一段永远是 255，
            // 于是整个电平几乎恒在 0.8 以上 —— 表现为"开启后一直在最亮，只有一首歌
            // 结束时才掉下来"。改成跟慢速平均比：鼓点落下来时比值才冲高，间奏会掉回去。
            let raw_mean = out.iter().sum::<f32>() / out.len().max(1) as f32;
            avg_level = avg_level * 0.988 + raw_mean * 0.012;
            let ratio = raw_mean / avg_level.max(0.004);
            let lv = (((ratio - 0.6) / 0.95).clamp(0.0, 1.0) * 255.0) as u8;

            let bytes: Vec<u8> = out
                .iter()
                .map(|v| ((v * gain).clamp(0.0, 1.0) * 255.0) as u8)
                .collect();

            let _ = app.emit_to("board", "viz", VizFrame { b: bytes, lv });
        }

        let _ = client.Stop();
        let _ = windows::Win32::Foundation::CloseHandle(ev);
        if let Some(reason) = dead {
            return Err(reason.to_string());
        }
        crate::logbuf::info("音频可视化：本次采集结束");
        Ok(())
    }
}

/// 读设备的 endpoint id（`IMMDevice::GetId` 返回的字符串由系统分配，要自己释放）。
#[cfg(windows)]
fn device_id(dev: &windows::Win32::Media::Audio::IMMDevice) -> String {
    use windows::core::PWSTR;
    use windows::Win32::System::Com::CoTaskMemFree;
    unsafe {
        match dev.GetId() {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
                s
            }
            Err(_) => {
                let _ = PWSTR::null();
                String::new()
            }
        }
    }
}

#[cfg(not(windows))]
fn capture(_app: &tauri::AppHandle) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

/// 时域包络：把窗口切成 N 段，每段取 RMS。
fn wave_bands(buf: &[f32], bands: usize) -> Vec<f32> {
    let win = 2048.min(buf.len());
    let src = &buf[buf.len() - win..];
    let mut out = vec![0.0f32; bands];
    let per = (win / bands).max(1);
    for (i, slot) in out.iter_mut().enumerate() {
        let a = i * per;
        let b = ((i + 1) * per).min(win);
        if a >= b {
            continue;
        }
        let mut sum = 0.0f32;
        for v in &src[a..b] {
            sum += v * v;
        }
        *slot = (sum / (b - a) as f32).sqrt();
    }
    out
}

/// 频谱：2048 点 FFT，按对数频率切成 N 段取幅度。
fn spectrum_bands(buf: &[f32], bands: usize, rate: f32) -> Vec<f32> {
    const N: usize = 2048;
    let win = N.min(buf.len());
    let src = &buf[buf.len() - win..];
    let mut re = vec![0.0f32; N];
    let mut im = vec![0.0f32; N];
    for i in 0..win {
        // 汉宁窗，减少旁瓣让曲线更干净
        let w = 0.5
            - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (win.max(2) - 1) as f32).cos();
        re[i] = src[i] * w;
    }
    fft(&mut re, &mut im);

    let mut out = vec![0.0f32; bands];
    let lo = 40.0f32;
    let hi = (rate / 2.0).min(16000.0);
    for (i, slot) in out.iter_mut().enumerate() {
        let f0 = lo * (hi / lo).powf(i as f32 / bands as f32);
        let f1 = lo * (hi / lo).powf((i + 1) as f32 / bands as f32);
        let k0 = ((f0 / rate) * N as f32).floor().max(1.0) as usize;
        let k1 = (((f1 / rate) * N as f32).ceil() as usize).min(N / 2).max(k0 + 1);
        let mut mag = 0.0f32;
        for k in k0..k1 {
            mag = mag.max((re[k] * re[k] + im[k] * im[k]).sqrt());
        }
        // 归一化后转 dB，再压到 0~1
        let db = 20.0 * (mag / N as f32 + 1e-9).log10();
        *slot = ((db + 78.0) / 78.0).clamp(0.0, 1.0);
    }
    out
}

/// 原地 radix-2 FFT（长度必须是 2 的幂）。自己写是为了不引依赖：
/// 2048 点每帧只跑一次，几十微秒，用不上通用库。
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    if n < 2 || n & (n - 1) != 0 {
        return;
    }
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        let mut i = 0;
        while i < n {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let ur = re[i + k];
                let ui = im[i + k];
                let vr = re[i + k + len / 2] * cr - im[i + k + len / 2] * ci;
                let vi = re[i + k + len / 2] * ci + im[i + k + len / 2] * cr;
                re[i + k] = ur + vr;
                im[i + k] = ui + vi;
                re[i + k + len / 2] = ur - vr;
                im[i + k + len / 2] = ui - vi;
                let nr = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = nr;
            }
            i += len;
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1kHz 正弦在 48kHz 采样下，峰值应落在约 1kHz 的那一段
    #[test]
    fn fft_peaks_at_input_frequency() {
        let mut re = vec![0.0f32; 2048];
        let mut im = vec![0.0f32; 2048];
        for i in 0..2048 {
            re[i] = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin();
        }
        fft(&mut re, &mut im);
        let mut best = 0usize;
        let mut best_mag = 0.0f32;
        for k in 1..1024 {
            let m = (re[k] * re[k] + im[k] * im[k]).sqrt();
            if m > best_mag {
                best_mag = m;
                best = k;
            }
        }
        let hz = best as f32 * 48000.0 / 2048.0;
        assert!((hz - 1000.0).abs() < 40.0, "峰值落在 {hz} Hz");
    }

    /// 波形分段：能量集中在后半段时，右边几段应该明显更大
    #[test]
    fn wave_bands_follow_energy_location() {
        let mut buf = vec![0.0f32; 2048];
        for v in buf.iter_mut().skip(1024) {
            *v = 0.5;
        }
        let out = wave_bands(&buf, 8);
        assert!(out[0] < 0.01, "前半段不该有能量");
        assert!(out[7] > 0.4, "后半段应当接近 0.5");
    }
}
