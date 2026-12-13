//! 任务栏歌词的原生窗口与自绘（B 方案）。
//!
//! 这是一个 **`Shell_TrayWnd` 的子窗口**，不是独立顶层窗口：
//! - z-order 由系统保证，永远在任务栏里面，点任务栏 / 开开始菜单都不会沉下去；
//! - 任务栏自动隐藏、全屏程序盖住任务栏、换显示器、改缩放，都跟着父窗口走；
//! - 不再需要"每 150ms 抢一次置顶"那套，也不用自己判全屏。
//!
//! 内容是 Direct2D + DirectWrite 画到一块 32bpp DIB 上，再用 `UpdateLayeredWindow`
//! 提交（子窗口 + per-pixel alpha 唯一的做法）。没有 WebView2，整个窗口几 MB。
//!
//! 线程模型：窗口和消息循环在**自己的线程**（`lyricsfloat-tray`），别的线程只往
//! 共享状态里写文本/几何，然后 PostMessage 让窗口线程去动窗口 —— 跨线程不碰 HWND。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetMessageW, GetWindowLongPtrW,
    KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetParent,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    GWL_STYLE, HTCLIENT, HTTRANSPARENT, HWND_TOP, MSG, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCHITTEST, WM_TIMER, WNDCLASSW,
    WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

/// 字号 / 粗细 / 颜色等，全部由前端下发。
#[derive(Clone, Debug)]
pub struct Style {
    pub font_family: String,
    /// 逻辑像素
    pub font_size: f64,
    pub font_weight: i32,
    /// 0xAARRGGBB
    pub color: u32,
    /// 0 左 / 1 中 / 2 右
    pub align: u8,
    /// 0 scroll（来回滚） / 1 省略号 / 2 缩小字号
    pub scroll: u8,
    /// 0 fade / 1 slide / 2 none
    pub anim: u8,
    /// 滑动方向：0 上 / 1 下 / 2 左 / 3 右（`anim = 1` 时才有意义）
    pub anim_dir: u8,
    /// 显示范围预览：画底色和边框
    pub debug: bool,
    /// 1 单行 / 2 双行（当前句 + 下一句或翻译）
    pub lines: u8,
    /// 显示封面
    pub cover: bool,
    /// 封面在 0 左 / 1 右
    pub cover_side: u8,
    /// 歌名 / 歌手摆哪：0 = 跟着歌词对齐，1 = 固定左，2 = 固定右
    pub info_pos: u8,
    /// 鼠标停留一下（0.3 秒）后显示媒体控件
    pub media: bool,
    /// 系统缩放（逻辑像素 → 物理像素）
    pub scale: f32,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 13.0,
            font_weight: 500,
            color: 0xFFFFFFFF,
            align: 0,
            scroll: 0,
            anim: 0,
            anim_dir: 0,
            debug: false,
            lines: 1,
            cover: false,
            cover_side: 0,
            info_pos: 0,
            media: false,
            scale: 1.0,
        }
    }
}

/// 窗口线程要的一整份快照
#[derive(Clone)]
struct Frame {
    text: String,
    /// 双行时第二行：有翻译就是翻译，否则是下一句
    second: String,
    /// 歌名 / 歌手：固定显示，不参与换句动画，独占整条高度
    title: String,
    artist: String,
    /// 鼠标停留够久，正在显示媒体控件
    hot: bool,
    /// 换句标记（曲目 + 句索引），变了才做换句动画
    key: u64,
    /// 上一句（动画期间要一起画）
    prev: String,
    /// 上一句的第二行：双行时两行要一起动，否则上下错位
    prev_second: String,
    /// 换句动画的起始时刻
    anim_at: Option<Instant>,
    style: Style,
    /// 窗口在父窗口客户区里的位置与尺寸（物理像素）
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    visible: bool,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            text: String::new(),
            second: String::new(),
            title: String::new(),
            artist: String::new(),
            hot: false,
            key: u64::MAX,
            prev: String::new(),
            prev_second: String::new(),
            anim_at: None,
            style: Style::default(),
            x: 0,
            y: 0,
            w: 220,
            h: 32,
            visible: false,
        }
    }
}

impl Frame {
    fn anim_p(&self) -> f32 {
        match self.anim_at {
            Some(t) => {
                // smoothstep：起手和收尾都慢一点，比线性"匀速推"自然。
                // 必须保证 f(0.5)=0.5 —— 淡入淡出是按 0.5 分成两段画的。
                let x = (t.elapsed().as_millis() as f32 / ANIM_MS).min(1.0);
                x * x * (3.0 - 2.0 * x)
            }
            None => 1.0,
        }
    }
}

static FRAME: Mutex<Option<Frame>> = Mutex::new(None);
/// 窗口句柄；0 = 还没建
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
/// 窗口线程是否已经在跑（只起一次）
static SPAWNED: Mutex<bool> = Mutex::new(false);

/// 封面：前端已经把图缩到 48×48 左右再传过来，这里只负责贴上去。
/// 存 RGBA（非预乘），画之前转成 D2D 要的 BGRA 预乘。
struct CoverImg {
    w: u32,
    h: u32,
    px: Vec<u8>,
}
static COVER: Mutex<Option<CoverImg>> = Mutex::new(None);
/// 当前是否在播放：媒体控件的第三个按钮据此画 ▶ 或 ⏸
static MEDIA_PLAYING: AtomicBool = AtomicBool::new(false);
/// 光标进入窗口的时刻（停留够久才切到媒体控件）
static HOVER_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// 命中测试要读"现在是不是媒体控件状态"，用原子量避免在 wndproc 里抢 FRAME 的锁
static HOT_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 媒体控件的三个按钮：光标悬停 / 按下的那一个。
/// 值 = 序号（0..2）+ 状态（0 无 / 1 悬停 / 2 按下 ×10），-1 = 没有
static MEDIA_HIT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// 媒体控件的实际几何（窗口内物理像素的起点与总宽），点击判定按它算
static MEDIA_GEOM: Mutex<Option<(f32, f32)>> = Mutex::new(None);

const WM_TRAY_REDRAW: u32 = WM_APP + 11;
const TIMER_ANIM: usize = 1;
/// 悬停探测：80ms 看一次光标，够跟手也不费
const TIMER_HOVER: usize = 2;
const HOVER_TICK_MS: u32 = 80;
/// 停留多久才算"要媒体控件"。以前是 1 秒，用户反馈太慢，压到 300ms
/// （人手移到上面本来就有一两百毫秒，太短会误触）
const HOT_DELAY_MS: f32 = 300.0;
/// 60fps
// 10ms ≈ 100fps：WM_TIMER 本身有 ~15ms 的量化误差，和 16ms 撞在一起会抖
const FRAME_MS: u32 = 10;
/// 换句动画时长（毫秒）
const ANIM_MS: f32 = 220.0;
/// 来回滚一个周期（毫秒）
const MARQUEE_MS: f32 = 12_000.0;

fn argb(c: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((c >> 16) & 0xFF) as f32 / 255.0,
        g: ((c >> 8) & 0xFF) as f32 / 255.0,
        b: (c & 0xFF) as f32 / 255.0,
        a: ((c >> 24) & 0xFF) as f32 / 255.0,
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// 封面边长：以前几乎占满整条高度，看着比字还重，压到 0.78 倍
fn cover_side(h: i32) -> f32 {
    let s = (h as f32 * 0.78).round();
    s.min(h as f32 - 2.0).max(0.0)
}

/// 圆角矩形的像素覆盖率（0..1，边缘按距离线性过渡，等于一层 AA）。
///
/// 封面的圆角是在 CPU 上做的：源图只有 48×48，直接改 alpha 比给
/// D2D 建几何 + 图层再 Push/Pop 便宜得多，也没有接口版本风险。
fn round_corner_coverage(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    if r <= 0.0 {
        return 1.0;
    }
    // 离最近的"直边段"有多远；直角区里就是到圆心的距离
    let cx = x.clamp(r, (w - r).max(r));
    let cy = y.clamp(r, (h - r).max(r));
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    (r + 0.5 - d).clamp(0.0, 1.0)
}

/// 填充一个圆角矩形（用当前画刷，只改 alpha）
fn rounded(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    radius: f32,
    alpha: f32,
    white: bool,
) {
    if r - l <= 1.0 || b - t <= 1.0 {
        return;
    }
    let rect = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: l, top: t, right: r, bottom: b },
        radiusX: radius.min((r - l) / 2.0),
        radiusY: radius.min((b - t) / 2.0),
    };
    unsafe {
        let v = if white { 1.0 } else { 0.0 };
        brush.SetColor(&D2D1_COLOR_F { r: v, g: v, b: v, a: alpha });
        let _ = rt.FillRoundedRectangle(&rect as *const _, brush);
    }
}

/// 一次绘制的产出，决定还要不要继续要下一帧
struct PaintOut {
    /// 横向还有滚动余量
    marquee: f32,
    /// 换句动画还没走完
    animating: bool,
}

/// 画布 + 设备资源。全部活在窗口线程里（COM 对象不跨线程）。
struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: Option<ID2D1DCRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    format: Option<IDWriteTextFormat>,
    /// 当前 format 对应的 (字体, 字号, 粗细)
    format_key: (String, i32, i32),
    mem_dc: HDC,
    bitmap: HGDIOBJ,
    old_bitmap: HGDIOBJ,
    dib_ptr: *mut u8,
    dib_w: i32,
    dib_h: i32,
    /// 窗口是不是已经显示过
    shown: bool,
}

impl Renderer {
    fn new() -> Result<Self, String> {
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(|e| e.to_string())?;
            let dwrite: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| e.to_string())?;
            let screen = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen);
            ReleaseDC(None, screen);
            Ok(Self {
                d2d,
                dwrite,
                target: None,
                brush: None,
                format: None,
                format_key: (String::new(), 0, 0),
                mem_dc,
                bitmap: HGDIOBJ::default(),
                old_bitmap: HGDIOBJ::default(),
                dib_ptr: std::ptr::null_mut(),
                dib_w: 0,
                dib_h: 0,
                shown: false,
            })
        }
    }

    /// 保证 DIB 是 w×h（32bpp premultiplied BGRA，自上而下）
    fn ensure_dib(&mut self, w: i32, h: i32) {
        if self.dib_w == w && self.dib_h == h && !self.dib_ptr.is_null() {
            return;
        }
        unsafe {
            if !self.bitmap.is_invalid() {
                SelectObject(self.mem_dc, self.old_bitmap);
                let _ = DeleteObject(self.bitmap);
                self.bitmap = HGDIOBJ::default();
                self.dib_ptr = std::ptr::null_mut();
            }
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    // 负高度 = 自上而下，跟 D2D 的坐标方向一致
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(self.mem_dc, &mut bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return;
            };
            let old = SelectObject(self.mem_dc, hbm);
            self.bitmap = HGDIOBJ(hbm.0);
            self.old_bitmap = old;
            self.dib_ptr = bits as *mut u8;
            self.dib_w = w;
            self.dib_h = h;
            // 尺寸变了，render target 的绑定也失效
            self.target = None;
        }
    }

    /// 字号只跟 (字体, 字号, 粗细) 有关，缓存一份 format，尺寸每帧再设
    fn format_for(&mut self, st: &Style, px: f32) -> Option<IDWriteTextFormat> {
        let weight = st.font_weight.clamp(100, 900);
        // 字号可能是小数（缩字号会收敛到 10.3 这种），用 0.1 精度做键
        let key = (st.font_family.clone(), (px * 10.0).round() as i32, weight);
        if self.format.is_some() && self.format_key == key {
            return self.format.clone();
        }
        unsafe {
            let family = wide(&st.font_family);
            let family = if family.is_empty() {
                wide("Microsoft YaHei UI")
            } else {
                family
            };
            let mut cstr = family;
            cstr.push(0);
            let created = self.dwrite.CreateTextFormat(
                PCWSTR(cstr.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT(weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px,
                // localeName 不能传 NULL：DirectWrite 会直接回 E_INVALIDARG（实测）
                w!("zh-cn"),
            );
            let fmt: IDWriteTextFormat = match created {
                Ok(f) => f,
                Err(e) => {
                    crate::logbuf::warn(&format!(
                        "任务栏歌词：创建字体失败（{} {px}px，{e:?}）",
                        st.font_family
                    ));
                    return None;
                }
            };
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            self.format = Some(fmt.clone());
            self.format_key = key;
            Some(fmt)
        }
    }

    fn make_layout(&mut self, st: &Style, text: &str, h: i32, px: f32) -> Option<(IDWriteTextLayout, f32)> {
        let fmt = self.format_for(st, px)?;
        unsafe {
            // 对齐**只在这里定一次**：layout 的宽度就是窗口宽度，文字在它里面
            // 靠 DWrite 对齐；绘制时 origin.x 固定从 0 起，不能再手工偏移一遍
            // （两边都算的话居中会偏到右边去）。滚动是例外，那种情况下由调用方
            // 临时改成 LEADING 再把 origin.x 往左推。
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let text16 = wide(text);
            // 布局宽度给一个"足够大"的值：NO_WRAP 下 DWrite 报告的宽度会被
            // maxWidth 截住，用窗口宽度建布局就永远量不出"这句话到底多宽"。
            // 绘制时位置由 origin 决定，跟布局盒子宽度无关。
            let layout: IDWriteTextLayout =
                self.dwrite.CreateTextLayout(&text16, &fmt, 100_000.0, h as f32).ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            // 要的是**文字实际宽度**
            let tw = if layout.GetMetrics(&mut m).is_ok() {
                m.width
            } else {
                h as f32
            };
            Some((layout, tw))
        }
    }

    fn paint(&mut self, hwnd: HWND, f: &Frame) -> Result<PaintOut, String> {
        let (w, h) = (f.w.max(16), f.h.max(8));
        let out = self.render(f, w, h)?;

        // 提交（一次调用同时完成位置、尺寸、内容）
        unsafe {
            let dst = POINT { x: f.x, y: f.y };
            let src = POINT { x: 0, y: 0 };
            let bf = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let psize = SIZE { cx: w, cy: h };
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst),
                Some(&psize),
                self.mem_dc,
                Some(&src),
                None,
                Some(&bf),
                ULW_ALPHA,
            )
            .map_err(|e| format!("UpdateLayeredWindow: {e}"))?;
            if !self.shown {
                self.shown = true;
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                // 首帧上屏记一条：出问题时能分清"窗口没建"和"建了但没画出来"
                crate::logbuf::info(&format!(
                    "任务栏歌词：首帧已提交 {w}x{h}px（客户区 {},{})",
                    f.x, f.y
                ));
            }
        }
        Ok(out)
    }

    /// 只把这一帧画到 DIB 上（不碰窗口）—— 窗口提交和单元测试都走这里
    fn render(&mut self, f: &Frame, w: i32, h: i32) -> Result<PaintOut, String> {
        self.ensure_dib(w, h);
        if self.dib_ptr.is_null() {
            return Err("DIB 创建失败".into());
        }

        if self.target.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let t = unsafe {
                self.d2d
                    .CreateDCRenderTarget(&props as *const _)
                    .map_err(|e| e.to_string())?
            };
            self.target = Some(t);
            // 画刷是**设备相关**资源：render target 一换，旧画刷就画不出东西了
            // （DrawTextLayout 只是返回错误，我们历来不看返回值 —— 表现是整条空白）。
            // 窗口改宽高（调最大宽度、任务栏高度变）都会走到这里，必须一起丢掉。
            self.brush = None;
        }
        let target = self.target.clone().unwrap();
        // windows-rs 的 COM 接口不继承方法：父接口要显式 cast 一份出来用
        let rt: ID2D1RenderTarget = target.cast().map_err(|e| e.to_string())?;

        unsafe {
            let rc = RECT { left: 0, top: 0, right: w, bottom: h };
            target.BindDC(self.mem_dc, &rc).map_err(|e| e.to_string())?;
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        }

        // 预览底色
        if f.style.debug {
            if self.brush.is_none() {
                let c = argb(0xFF000000);
                self.brush = unsafe { rt.CreateSolidColorBrush(&c as *const _, None).ok() };
            }
            if let Some(br) = &self.brush {
                unsafe {
                    br.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.55 });
                    let r = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
                    let _ = rt.FillRectangle(&r as *const _, br);
                }
            }
        }

        let out = self.draw_text(&rt, f, w, h)?;

        unsafe {
            let _ = rt.EndDraw(None, None);
        }
        Ok(out)
    }

    fn draw_text(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        w: i32,
        h: i32,
    ) -> Result<PaintOut, String> {
        let scale = f.style.scale;
        let pad = (10.0 * scale).round();
        let mut left = pad;
        let mut right = w as f32 - pad;

        // 封面：正方形、垂直居中、贴左或贴右，右边那个从文字区里切走
        if f.style.cover {
            if let Some(gap) = self.draw_cover(rt, f, h, left, right) {
                let side = cover_side(h);
                if f.style.cover_side == 1 {
                    right -= side + gap;
                } else {
                    left += side + gap;
                }
            }
        }
        if right - left < 16.0 {
            return Ok(PaintOut { marquee: 0.0, animating: false });
        }

        // 鼠标停留够久：这一条换成媒体控件。
        // **没有歌词时不换**：那会儿显示的只是歌名，换成控件没有任何意义，
        // 反而让人以为歌词没了。
        if f.hot && f.style.media && !f.text.trim().is_empty() {
            self.draw_media(rt, f, left, right, h)?;
            return Ok(PaintOut { marquee: 0.0, animating: false });
        }

        let base = (f.style.font_size.max(6.0) * scale as f64).clamp(6.0, 200.0) as f32;

        // 歌名 / 歌手：独立的一块，固定在文字区开头，**独占整条高度**、
        // 不参与换句动画 —— 换句时只有歌词在动，标题那一段是钉住的。
        let title = f.title.trim();
        let artist = f.artist.trim();
        // 信息块摆哪边：0 = 跟着歌词的对齐走（"靠近歌词"），1/2 是固定左右
        let info_right = match f.style.info_pos {
            1 => false,
            2 => true,
            _ => f.style.align == 2,
        };
        if !title.is_empty() || !artist.is_empty() {
            let gap = (10.0 * scale).round();
            // 两个都在：歌名一行、歌手一行（各自半高）；只剩一个就独占整条高度
            let both = !title.is_empty() && !artist.is_empty();
            let rows = if both { 2 } else { 1 };
            let row_h = (h / rows).max(10);
            let px_info =
                (base * 0.92).min(row_h as f32 * 0.80).max(6.0);
            let need = self
                .measure(&f.style, if title.len() >= artist.len() { title } else { artist }, h, px_info)
                .max(self.measure(&f.style, title, h, px_info))
                .max(self.measure(&f.style, artist, h, px_info))
                + gap;
            // 最多让这一块占六成宽，剩下的必须留给歌词
            let info_w = need.min(((right - left) * 0.6).max(0.0));
            if info_w > 12.0 {
                let a = if info_right { right - info_w } else { left };
                // 文字从 a 开始画，右侧留出 gap 当和歌词的间距
                let text_a = a;
                let text_b = a + info_w - gap;
                if both {
                    self.draw_plain(rt, f, title, text_a, text_b, row_h, 0.0, px_info, 0.66)?;
                    self.draw_plain(
                        rt, f, artist, text_a, text_b, row_h, row_h as f32,
                        px_info * 0.92, 0.54,
                    )?;
                } else {
                    let only = if title.is_empty() { artist } else { title };
                    let px = (base * 0.92).min(h as f32 * 0.58).max(6.0);
                    self.draw_plain(rt, f, only, text_a, text_b, h, 0.0, px, 0.62)?;
                }
                if info_right {
                    // 歌词区右边收到信息块左侧，再让出 gap
                    right = a - gap;
                } else {
                    left = a + info_w;
                }
            }
        }
        if right - left < 16.0 {
            return Ok(PaintOut { marquee: 0.0, animating: false });
        }

        // 双行：上下各占一半，字号一起缩到半行放得下（不缩就会上下互相压）
        if f.style.lines == 2 && !f.second.trim().is_empty() {
            let row_h = (h / 2).max(10);
            let px1 = (base * 0.84).min(row_h as f32 * 0.80).max(6.0);
            let px2 = (px1 * 0.86).max(6.0);
            // 两行**一起**动：第二行也带上自己的上一句，用同一个进度。
            // 只让第一行动、第二行直接跳到新内容，看着就是上下错开。
            let out = self.draw_line(
                rt, f, &f.text, &f.prev, left, right, row_h, 0.0, px1, 1.0, true,
            )?;
            self.draw_line(
                rt,
                f,
                &f.second,
                &f.prev_second,
                left,
                right,
                row_h,
                row_h as f32,
                px2,
                0.62,
                true,
            )?;
            return Ok(out);
        }
        self.draw_line(rt, f, &f.text, &f.prev, left, right, h, 0.0, base, 1.0, true)
    }

    /// 量一段文字的宽度（跟 `draw_line` 用同一套排版参数）
    fn measure(&mut self, st: &Style, text: &str, h: i32, px: f32) -> f32 {
        match self.make_layout(st, text, h, px) {
            Some((_, tw)) => tw,
            None => 0.0,
        }
    }

    /// 画一段**静态**文字：不滚动、不淡入淡出，太长就截断加省略号。
    /// 歌名 / 歌手走这条路 —— 它们要一直钉在那儿。
    #[allow(clippy::too_many_arguments)]
    fn draw_plain(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        text: &str,
        left: f32,
        right: f32,
        row_h: i32,
        y_off: f32,
        px: f32,
        alpha: f32,
    ) -> Result<(), String> {
        let avail = (right - left).max(8.0);
        let (mut layout, mut tw) = self.make_layout(&f.style, text, row_h, px).ok_or("排版失败")?;
        // 留 1px 余量：量出来的宽度和可用宽度相等时（浮点误差）也会判成"放不下"，
        // 于是"歌名"被截成"歌…"。
        if tw > avail + 1.0 {
            let mut lo = 0usize;
            let mut hi = text.chars().count();
            let mut best = String::from("…");
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                let cut: String = text.chars().take(mid).collect::<String>() + "…";
                let (_, cw) = self
                    .make_layout(&f.style, &cut, row_h, px)
                    .ok_or("排版失败")?;
                if cw <= avail {
                    best = cut;
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let (l2, t2) = self
                .make_layout(&f.style, &best, row_h, px)
                .ok_or("排版失败")?;
            layout = l2;
            tw = t2;
        }
        let _ = tw;
        let color = argb(f.style.color);
        if self.brush.is_none() {
            self.brush = unsafe { rt.CreateSolidColorBrush(&color as *const _, None).ok() };
        }
        let brush = self.brush.clone().ok_or("画刷创建失败")?;
        unsafe {
            brush.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.5 * alpha });
            let _ = rt.DrawTextLayout(
                D2D_POINT_2F { x: left, y: y_off + 1.0 },
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            brush.SetColor(&D2D1_COLOR_F {
                r: color.r,
                g: color.g,
                b: color.b,
                a: color.a * alpha,
            });
            let _ = rt.DrawTextLayout(
                D2D_POINT_2F { x: left, y: y_off },
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        Ok(())
    }

    /// 画封面。返回文字要给它让出的间距（物理像素），没有封面时 None。
    fn draw_cover(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        h: i32,
        left: f32,
        right: f32,
    ) -> Option<f32> {
        let side = cover_side(h);
        if side < 8.0 {
            return None;
        }
        let g = COVER.lock().ok()?;
        let img = g.as_ref()?;
        // 前端给的是 RGBA 非预乘，D2D 要 BGRA 预乘。
        // 顺手把四个角按圆角裁掉：任务栏那一条太矮，方角看着像贴了张色卡，
        // 圆角（和歌词面板里的封面同一个观感）才像是"缩略图"。
        let radius = img.w.min(img.h) as f32 * 0.26;
        let mut buf: Vec<u8> = Vec::with_capacity(img.px.len());
        for (i, c) in img.px.chunks_exact(4).enumerate() {
            let x = (i as u32 % img.w) as f32 + 0.5;
            let y = (i as u32 / img.w) as f32 + 0.5;
            let cov = round_corner_coverage(x, y, img.w as f32, img.h as f32, radius);
            let a = (c[3] as f32 * cov).round() as u32;
            let r = (c[0] as u32 * a / 255) as u8;
            let gg = (c[1] as u32 * a / 255) as u8;
            let b = (c[2] as u32 * a / 255) as u8;
            buf.extend_from_slice(&[b, gg, r, a as u8]);
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bmp = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: img.w,
                    height: img.h,
                },
                Some(buf.as_ptr() as *const core::ffi::c_void),
                img.w * 4,
                &props as *const _,
            )
        }
        .ok()?;

        let x = if f.style.cover_side == 1 {
            right - side
        } else {
            left
        };
        let y = (h as f32 - side) / 2.0;
        let dst = D2D_RECT_F {
            left: x,
            top: y,
            right: x + side,
            bottom: y + side,
        };
        unsafe {
            let _ = rt.DrawBitmap(
                &bmp,
                Some(&dst as *const _),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        Some((8.0 * f.style.scale).max(5.0))
    }

    /// 悬停时这一条变成「上一曲 / 播放暂停 / 下一曲」。
    ///
    /// 三件事跟以前不一样：
    /// - 宽度只有三个按钮那么宽（以前铺满整条），**跟着文字的位置走**；
    /// - 垫一层圆角底色，一眼能看出这是个控件而不是换了句歌词；
    /// - 光标悬停 / 按下都有反馈。
    fn draw_media(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        left: f32,
        right: f32,
        h: i32,
    ) -> Result<(), String> {
        let scale = f.style.scale;
        let avail = right - left;
        if avail < 40.0 {
            return Ok(());
        }
        let color = argb(f.style.color);
        if self.brush.is_none() {
            self.brush = unsafe { rt.CreateSolidColorBrush(&color as *const _, None).ok() };
        }
        let brush = self.brush.clone().ok_or("画刷创建失败")?;

        // 每个按钮**正方形**（边长 = 条高减上下留白），之间留一点缝。
        // Windows 11 的任务栏/工具栏按钮就是这个比例：正方形 + 小圆角。
        let btn = ((h as f32 - 6.0 * scale).round()).clamp(10.0, 40.0);
        let icon = (btn * 0.52).clamp(9.0, 20.0);
        let gap = (3.0 * scale).round().max(2.0);
        let strip_w = (btn * 3.0 + gap * 2.0).min(avail);
        let btns = 3.0f32;
        let real_gap = ((strip_w - btn * btns) / 2.0).max(0.0);
        let x0 = match f.style.align {
            2 => right - strip_w,
            1 => left + (avail - strip_w) / 2.0,
            _ => left,
        };
        // 命中判定要跟绘制用同一份几何
        if let Ok(mut g) = MEDIA_GEOM.lock() {
            *g = Some((x0, strip_w));
        }
        // Win11 的按钮圆角很小，4~5px 就够
        let r = (4.0 * scale).max(2.5);
        let hit = MEDIA_HIT.load(Ordering::Relaxed);
        let zone_hit = hit.div_euclid(10);
        let state = hit.rem_euclid(10);
        let playing = MEDIA_PLAYING.load(Ordering::Relaxed);
        // Segoe MDL2：E892 上一曲 / E768 播放 / E769 暂停 / E893 下一曲
        let items = ["\u{E892}", if playing { "\u{E769}" } else { "\u{E768}" }, "\u{E893}"];
        for (i, s) in items.iter().enumerate() {
            let bx = x0 + (btn + real_gap) * i as f32;
            // 三档，按 Windows 11 那套来：常态几乎透明，悬停一层薄白，按下再深一点
            let hovered = hit >= 0 && zone_hit == i as i32;
            let a = if hovered {
                if state >= 2 { 0.16 } else { 0.10 }
            } else {
                0.05
            };
            let top = (h as f32 - btn) / 2.0;
            rounded(rt, &brush, bx, top, bx + btn, top + btn, r, a, true);
            let Some((lay, tw)) = self.symbol_layout(s, h, icon) else {
                continue;
            };
            let cx = bx + btn / 2.0;
            unsafe {
                let icon_a = if hovered && state >= 2 { 0.82 } else { 1.0 };
                brush.SetColor(&D2D1_COLOR_F {
                    r: color.r,
                    g: color.g,
                    b: color.b,
                    a: color.a * icon_a,
                });
                let _ = rt.DrawTextLayout(
                    D2D_POINT_2F { x: cx - tw / 2.0, y: 0.0 },
                    &lay,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
        Ok(())
    }

    /// 图标字体（Segoe MDL2 Assets）的排版。不能走 format_for：
    /// 那个带缓存、并且用的是歌词自己的字体。
    fn symbol_layout(&mut self, text: &str, h: i32, px: f32) -> Option<(IDWriteTextLayout, f32)> {
        let family: Vec<u16> = "Segoe MDL2 Assets\0".encode_utf16().collect();
        unsafe {
            let fmt: IDWriteTextFormat = self
                .dwrite
                .CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    None,
                    DWRITE_FONT_WEIGHT(400),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    px,
                    w!("zh-cn"),
                )
                .ok()?;
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let t = wide(text);
            let layout: IDWriteTextLayout = self
                .dwrite
                .CreateTextLayout(&t, &fmt, 100_000.0, h as f32)
                .ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            let tw = if layout.GetMetrics(&mut m).is_ok() {
                m.width
            } else {
                px
            };
            Some((layout, tw))
        }
    }

    /// 画一行（含超长处理和换句动画），在 [left, right] 里水平摆放、
    /// 在自己的 row_h 里垂直居中，整体再偏移 y_off。
    #[allow(clippy::too_many_arguments)]
    fn draw_line(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        text: &str,
        prev: &str,
        left: f32,
        right: f32,
        row_h: i32,
        y_off: f32,
        base_px: f32,
        alpha: f32,
        anim: bool,
    ) -> Result<PaintOut, String> {
        let avail = (right - left).max(8.0);
        let text = if text.is_empty() { " " } else { text };

        let (mut layout, mut tw) = self
            .make_layout(&f.style, text, row_h, base_px)
            .ok_or("排版失败")?;
        let mut font_px = base_px;

        if f.style.scroll == 2 && tw > avail {
            // 用**字号**缩，不用缩放变换：缩放只改绘制不改布局，裁掉的部分补不回来。
            // 一次到位算不准（字号取整、字距不按比例缩），所以按实测宽度迭代几次。
            let floor = (base_px * 0.55).max(6.0);
            for _ in 0..6 {
                let next = (font_px * (avail / tw.max(1.0)) * 0.985).max(floor);
                if (next - font_px).abs() < 0.15 {
                    break;
                }
                font_px = next;
                let (l2, t2) = self
                    .make_layout(&f.style, text, row_h, font_px)
                    .ok_or("排版失败")?;
                layout = l2;
                tw = t2;
                if tw <= avail {
                    break;
                }
            }
        }

        // 缩到下限还放不下、或者本来就是省略号模式：截断加省略号，
        // 宁可少几个字，也不要让字被窗口边界切一半
        if f.style.scroll != 0 && tw > avail {
            let mut lo = 0usize;
            let mut hi = text.chars().count();
            let mut best = String::from("…");
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                let cut: String = text.chars().take(mid).collect::<String>() + "…";
                let (_, cw) = self
                    .make_layout(&f.style, &cut, row_h, font_px)
                    .ok_or("排版失败")?;
                if cw <= avail {
                    best = cut;
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let (l3, t3) = self
                .make_layout(&f.style, &best, row_h, font_px)
                .ok_or("排版失败")?;
            layout = l3;
            tw = t3;
        }

        let marquee = if f.style.scroll == 0 && tw > avail {
            tw - avail
        } else {
            0.0
        };
        let p = if f.style.anim == 2 { 1.0 } else { f.anim_p() };
        let animating = anim && p < 1.0 && !prev.is_empty();
        let color = argb(f.style.color);
        if self.brush.is_none() {
            self.brush = unsafe { rt.CreateSolidColorBrush(&color as *const _, None).ok() };
        }
        let brush = self.brush.clone().ok_or("画刷创建失败")?;

        // 滚动偏移：余弦往返，两端自然停顿（近似 CSS 的 alternate + 停顿）
        let dx = if marquee > 0.5 {
            let t = f.anim_at.map(|a| a.elapsed().as_millis() as f32).unwrap_or(0.0);
            let phase = (t % MARQUEE_MS) / MARQUEE_MS;
            let q = (1.0 - (phase * std::f32::consts::TAU).cos()) / 2.0;
            -marquee * q
        } else {
            0.0
        };
        // 需要横向滚动时一律从左边起（居中的文字没法滚）
        let start_x = if marquee > 0.5 {
            left + dx
        } else {
            match f.style.align {
                2 => right - tw,
                1 => left + (avail - tw) / 2.0,
                _ => left,
            }
        };

        unsafe {
            // 一层淡影先画（压在字下面）：任务栏底色不确定，保证任何底色上都读得清
            let draw = |layout: &IDWriteTextLayout, x: f32, y: f32, a_mul: f32| {
                let k = a_mul * alpha;
                let shadow = D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.55 * k,
                };
                brush.SetColor(&shadow as *const _);
                let _ = rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x,
                        y: y + y_off + 1.0,
                    },
                    layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                let solid = D2D1_COLOR_F {
                    r: color.r,
                    g: color.g,
                    b: color.b,
                    a: color.a * k,
                };
                brush.SetColor(&solid as *const _);
                let _ = rt.DrawTextLayout(
                    D2D_POINT_2F { x, y: y + y_off },
                    layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            };

            if !animating {
                draw(&layout, start_x, 0.0, 1.0);
            } else if f.style.anim == 0 {
                // 淡入 = **依次**淡出旧的、再淡入新的。
                //
                // 原来两句同时画（旧的 1-p、新的 p），两层字在同一个位置叠着，
                // 新的压在上面、旧的只剩尾巴露出来，看着就是"下一句先出来、
                // 上一句半天不走"。文字不能这么交叉淡入，改成让开时间。
                let old_a = (1.0 - p / 0.5).clamp(0.0, 1.0);
                let new_a = ((p - 0.42) / 0.58).clamp(0.0, 1.0);
                if old_a > 0.01 {
                    if let Some((old_layout, _)) = self.make_layout(&f.style, prev, row_h, font_px) {
                        draw(&old_layout, start_x, 0.0, old_a);
                    }
                }
                if new_a > 0.01 {
                    draw(&layout, start_x, 0.0, new_a);
                }
            } else {
                // 滑动：新的从方向的反面推进来，旧的往方向那一侧退出去，
                // 两者位置不同、可以同时画（不会叠字）。
                let hf = row_h as f32;
                let wf = avail;
                let (ox_new, oy_new, ox_old, oy_old) = match f.style.anim_dir {
                    1 => (0.0, -hf * (1.0 - p), 0.0, hf * p), // 向下：新从上面来
                    2 => (wf * (1.0 - p), 0.0, -wf * p, 0.0), // 向左：新从右边来
                    3 => (-wf * (1.0 - p), 0.0, wf * p, 0.0), // 向右：新从左边来
                    _ => (0.0, hf * (1.0 - p), 0.0, -hf * p), // 向上（默认）：新从下面来
                };
                if let Some((old_layout, _)) = self.make_layout(&f.style, prev, row_h, font_px) {
                    draw(&old_layout, start_x + ox_old, oy_old, 1.0 - p);
                }
                draw(&layout, start_x + ox_new, oy_new, p);
            }
        }

        Ok(PaintOut { marquee, animating })
    }

    fn _unused_end_marker(&self) {}

}

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

/// 悬停探测：光标在窗口里停够 1 秒就切到媒体控件，离开立刻恢复文字。
///
/// 窗口平时是 `HTTRANSPARENT`（点击穿透），收不到鼠标消息，所以只能主动去问
/// `GetCursorPos`。要切到控件时把 `WS_EX_TRANSPARENT` 摘掉并把命中测试改成
/// `HTCLIENT`，这几百毫秒里那三个按钮才是能点的。
fn hover_tick(hwnd: HWND) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};

    let f = snapshot();
    if !f.visible || !f.style.media || f.text.trim().is_empty() {
        if f.hot {
            set_hot(hwnd, false);
        }
        if let Ok(mut g) = HOVER_AT.lock() {
            *g = None;
        }
        return;
    }

    let mut wr = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
        return;
    }
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    let inside = pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom;
    if !inside {
        if let Ok(mut g) = HOVER_AT.lock() {
            *g = None;
        }
        if f.hot {
            set_hot(hwnd, false);
        }
        return;
    }

    let mut g = match HOVER_AT.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let since = *g.get_or_insert_with(Instant::now);
    if !f.hot && since.elapsed().as_millis() as f32 >= HOT_DELAY_MS {
        drop(g);
        set_hot(hwnd, true);
    }
}

/// 切换"这一条是文字还是媒体控件"
fn set_hot(hwnd: HWND, hot: bool) {
    {
        let mut g = match FRAME.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let f = g.get_or_insert_with(Frame::default);
        if f.hot == hot {
            return;
        }
        f.hot = hot;
    }
    HOT_NOW.store(hot, Ordering::Relaxed);
    if !hot {
        // 控件收起来了，悬停/按下的高亮也别留着
        set_media_hit(None, 0);
    }
    unsafe {
        // 显示控件时不再穿透，否则按钮点不到
        let cur = windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
        );
        let bit = WS_EX_TRANSPARENT.0 as i32;
        let next = if hot { cur & !bit } else { cur | bit };
        if next != cur {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowLongW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
                next,
            );
        }
    }
    request_draw();
}

/// 三个按钮的位置是**画的时候算的**（跟对齐、封面、歌名宽度都有关），
/// 所以命中判定读绘制时缓存下来的那份几何，不在这里重算一遍。
fn media_zone(x: u32) -> Option<u32> {
    let g = MEDIA_GEOM.lock().ok()?;
    let (x0, w) = (*g)?;
    if w <= 1.0 {
        return None;
    }
    let rel = x as f32 - x0;
    if rel < 0.0 || rel >= w {
        return None;
    }
    Some(((rel * 3.0 / w) as u32).min(2))
}

/// 光标落在哪一格里（给悬停高亮用）
fn set_media_hit(zone: Option<u32>, state: i32) {
    let v = match zone {
        Some(z) => z as i32 + state * 10,
        None => -1,
    };
    if MEDIA_HIT.swap(v, Ordering::Relaxed) != v {
        request_draw();
    }
}

/// 点媒体控件。调用的是 player 里那几个命令后面的实现，异步的丢进运行时里跑。
fn media_click(hwnd: HWND, x: u32) {
    let f = snapshot();
    if !f.hot {
        return;
    }
    match media_zone(x) {
        Some(0) => {
            tauri::async_runtime::spawn(async {
                let _ = crate::player::media_prev().await;
            });
        }
        Some(1) => {
            let playing = MEDIA_PLAYING.load(Ordering::Relaxed);
            // 先把图标切过去，别等播放器回报（SMTC 有时几百毫秒才更新）
            MEDIA_PLAYING.store(!playing, Ordering::Relaxed);
            request_draw();
            tauri::async_runtime::spawn(async move {
                let _ = crate::player::media_set(!playing).await;
            });
        }
        Some(_) => {
            tauri::async_runtime::spawn(async {
                let _ = crate::player::media_next().await;
            });
        }
        None => {}
    }
    // 点完停留计时重新算，避免刚点完就切回文字
    if let Ok(mut g) = HOVER_AT.lock() {
        *g = Some(Instant::now());
    }
    let _ = hwnd;
}

/// 窗口过程
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // 任务栏重建（explorer 重启）后要重新附着
    static TASKBAR_CREATED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let created = *TASKBAR_CREATED.get_or_init(|| {
        let name = wide("TaskbarCreated");
        let mut n = name;
        n.push(0);
        unsafe { RegisterWindowMessageW(PCWSTR(n.as_ptr())) }
    });

    match msg {
        WM_NCCREATE => LRESULT(1),
        // 点击穿透：子窗口跟任务栏的按钮不在同一个线程，光靠 WS_EX_TRANSPARENT
        // 穿不过去（那个只对同线程窗口有效），必须在命中测试里直接说"我不在这"。
        // 例外是悬停出媒体控件的那一会儿：那时候要能点。
        WM_NCHITTEST => {
            if HOT_NOW.load(Ordering::Relaxed) {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_LBUTTONDOWN => {
            let x = (lp.0 as u32) & 0xFFFF;
            set_media_hit(media_zone(x), 2);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if HOT_NOW.load(Ordering::Relaxed) {
                let x = (lp.0 as u32) & 0xFFFF;
                set_media_hit(media_zone(x), 1);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lp.0 as u32) & 0xFFFF;
            media_click(hwnd, x);
            set_media_hit(media_zone(x), 0);
            LRESULT(0)
        }
        // 父窗口（任务栏）销毁时我们会跟着销毁 —— explorer 重启就是这条路。
        // 记下来让守护线程重建，不能留着失效的句柄。
        WM_DESTROY => {
            HWND_RAW.store(0, Ordering::SeqCst);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m == created && created != 0 => {
            attach_to_taskbar(hwnd);
            paint_once(hwnd);
            LRESULT(0)
        }
        WM_TRAY_REDRAW => {
            paint_once(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ANIM => {
            paint_once(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_HOVER => {
            hover_tick(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// 找任务栏窗口并把自己挂进去
fn attach_to_taskbar(hwnd: HWND) {
    unsafe {
        let Ok(tb) = FindWindowW(w!("Shell_TrayWnd"), None) else {
            crate::logbuf::warn("任务栏歌词：没找到 Shell_TrayWnd，等 TaskbarCreated 再挂");
            return;
        };
        if SetParent(hwnd, tb).is_err() {
            crate::logbuf::error("任务栏歌词：SetParent 失败");
            return;
        }
        // SetParent 不会自动改样式：手动换成 WS_CHILD，去掉 WS_POPUP
        let cur = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let next = (cur & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, next);
        // 改了样式要让系统重新算一遍窗口（否则还按 popup 的行为走），
        // 顺便把自己提到子窗口链顶端 —— 任务栏自己也有若干子窗口
        let _ = SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
        crate::logbuf::info(&format!("任务栏歌词：已附着到任务栏 hwnd={:?}", hwnd.0));
    }
}

/// 起窗口线程（只一次），等窗口真的建好
pub fn ensure() -> Result<(), String> {
    {
        let mut g = SPAWNED.lock().map_err(|e| e.to_string())?;
        if !*g {
            *g = true;
            std::thread::Builder::new()
                .name("lyricsfloat-tray".into())
                .spawn(run_window_thread)
                .map_err(|e| format!("任务栏歌词线程启动失败：{e}"))?;
        }
    }
    for _ in 0..100 {
        if alive() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err("任务栏歌词窗口创建超时".into())
}

fn run_window_thread() {
    // 把系统定时器精度提到 1ms：默认 15.6ms 的粒度会让 10ms 的动画帧被量化成
    // 15/31ms 一跳，看着就是"一顿一顿"。（winmm 没开对应的 windows crate feature，
    // 两个函数直接声明更省事；进程退出时精度自动失效，不用还原。）
    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    unsafe {
        let _ = timeBeginPeriod(1);
    }
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let class_name = w!("LyricsFloatTrayLyric");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            // NOPARENTNOTIFY：挂载 / 卸载不打扰 explorer
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOPARENTNOTIFY,
            class_name,
            PCWSTR::null(),
            WS_POPUP | WS_CLIPSIBLINGS,
            0,
            0,
            240,
            32,
            None,
            None,
            hinst,
            None,
        ) else {
            crate::logbuf::error("任务栏歌词：创建原生窗口失败");
            return;
        };

        HWND_RAW.store(hwnd.0 as isize, Ordering::SeqCst);
        RENDERER.with(|r| {
            match Renderer::new() {
                Ok(rd) => *r.borrow_mut() = Some(rd),
                Err(e) => crate::logbuf::error(&format!("任务栏歌词：Direct2D 初始化失败（{e}）")),
            }
        });
        attach_to_taskbar(hwnd);
        crate::logbuf::info("任务栏歌词：原生窗口线程已启动（子窗口 + Direct2D）");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        HWND_RAW.store(0, Ordering::SeqCst);
        // 窗口没了（任务栏被销毁 / explorer 重启）：允许下次 ensure 重新起线程
        if let Ok(mut g) = SPAWNED.lock() {
            *g = false;
        }
        RENDERER.with(|r| {
            if let Ok(mut b) = r.try_borrow_mut() {
                *b = None;
            }
        });
    }
}

fn snapshot() -> Frame {
    let g = match FRAME.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.clone().unwrap_or_default()
}

/// 画一帧并决定下一次要不要定时器
fn paint_once(hwnd: HWND) {
    let f = snapshot();
    if !f.visible {
        RENDERER.with(|r| {
            if let Ok(mut b) = r.try_borrow_mut() {
                if let Some(rd) = b.as_mut() {
                    rd.shown = false;
                }
            }
        });
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = KillTimer(hwnd, TIMER_ANIM);
            let _ = KillTimer(hwnd, TIMER_HOVER);
        }
        return;
    }

    // 悬停探测常驻：每 80ms 看一次光标（只在要显示媒体控件时才有意义，
    // 但 timer 本身开销可以忽略，省得来回起停）
    unsafe {
        SetTimer(hwnd, TIMER_HOVER, HOVER_TICK_MS, None);
    }

    let mut busy = false;
    RENDERER.with(|r| {
        let mut b = match r.try_borrow_mut() {
            Ok(b) => b,
            Err(_) => return,
        };
        let Some(rd) = b.as_mut() else { return };
        match rd.paint(hwnd, &f) {
            Ok(out) => busy = out.marquee > 0.5 || out.animating,
            Err(e) => crate::logbuf::warn(&format!("任务栏歌词：绘制失败（{e}）")),
        }
    });

    unsafe {
        if busy {
            SetTimer(hwnd, TIMER_ANIM, FRAME_MS, None);
        } else {
            let _ = KillTimer(hwnd, TIMER_ANIM);
        }
    }
}

fn request_draw() {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(HWND(raw as _), WM_TRAY_REDRAW, WPARAM(0), LPARAM(0));
    }
}

/// 一次下发这一条要显示的全部文字。
///
/// `text` 只是**歌词这一句**（没有歌词时是空串），歌名 / 歌手单独给：
/// 它们要固定在左边、不跟着换句动画动，混进同一串就没法分开画了。
///
/// `key` 变了才播换句动画；两个行（`text` / `second`）会一起动。
///
/// 返回"这一句是不是真的换了"：调用方要靠它决定要不要重新识别一次任务栏空档
/// （图标增减、任务栏重排以后，位置得跟着变）。
pub fn set_line(
    text: String,
    second: String,
    title: String,
    artist: String,
    playing: bool,
    key: u64,
) -> bool {
    // 播放状态跟文字一起推：单独一条 `tray_playing` 在窗口还没建好的那几拍会被丢掉，
    // 于是首次显示永远是「暂停」，图标和实际状态对不上（用户看到的就是"播放/暂停反了"）。
    MEDIA_PLAYING.store(playing, Ordering::Relaxed);
    let mut changed = false;
    if let Ok(mut g) = FRAME.lock() {
        let f = g.get_or_insert_with(Frame::default);
        if f.key != key {
            if f.key != u64::MAX {
                f.prev = std::mem::take(&mut f.text);
                f.prev_second = std::mem::take(&mut f.second);
            }
            // 换句 = 换句动画的起点，也是横向滚动的起点（不然首次显示永远不滚）
            f.anim_at = Some(Instant::now());
            changed = true;
        }
        f.text = text;
        f.second = second;
        f.title = title;
        f.artist = artist;
        f.key = key;
    }
    request_draw();
    changed
}

/// 改样式
pub fn set_style(style: Style) {
    if let Ok(mut g) = FRAME.lock() {
        let f = g.get_or_insert_with(Frame::default);
        f.style = style;
    }
    request_draw();
}

/// 封面：RGBA 原始像素（前端 canvas 缩好的小图）
pub fn set_cover(w: u32, h: u32, px: Vec<u8>) {
    if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
        return;
    }
    let mut g = match COVER.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    *g = Some(CoverImg { w, h, px });
    drop(g);
    request_draw();
}

pub fn clear_cover() {
    let mut g = match COVER.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if g.is_some() {
        *g = None;
        drop(g);
        request_draw();
    }
}

/// 播放状态变了：媒体控件的 ▶/⏸ 要跟着换
pub fn set_media_playing(playing: bool) {
    if MEDIA_PLAYING.swap(playing, Ordering::Relaxed) != playing {
        request_draw();
    }
}

/// 只改这一句的颜色（封面取色 / 间奏淡化都由前端算好再传）
pub fn set_color(color: u32) {
    let changed = {
        let mut g = match FRAME.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let f = g.get_or_insert_with(Frame::default);
        let changed = f.style.color != color;
        f.style.color = color;
        changed
    };
    if changed {
        request_draw();
    }
}

/// 只改系统缩放（位置算出来才知道，比样式晚一步）
pub fn set_scale(scale: f32) {
    let changed = {
        let mut g = match FRAME.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let f = g.get_or_insert_with(Frame::default);
        let changed = (f.style.scale - scale).abs() > 0.01;
        f.style.scale = scale;
        changed
    };
    if changed {
        request_draw();
    }
}

/// 设几何（父窗口客户区坐标 + 物理像素尺寸）与可见性
pub fn place(x: i32, y: i32, w: i32, h: i32, visible: bool) {
    if let Ok(mut g) = FRAME.lock() {
        let f = g.get_or_insert_with(Frame::default);
        f.x = x;
        f.y = y;
        f.w = w.max(16);
        f.h = h.max(8);
        f.visible = visible;
    }
    request_draw();
}

pub fn set_visible(visible: bool) {
    if let Ok(mut g) = FRAME.lock() {
        let f = g.get_or_insert_with(Frame::default);
        f.visible = visible;
    }
    request_draw();
}

/// 窗口是不是还活着。
///
/// **不能只看 `HWND_RAW` 非零**：改任务栏对齐方式 / 图标缩放都会重启 explorer，
/// 任务栏连同我们的子窗口一起被销毁，而 `WM_DESTROY` 是发给窗口线程的 —— 那几拍
/// 里句柄还留在原子量上，`alive()` 照样返回 true，守护线程就一直往一个死窗口上画，
/// 用户看到的就是"改了图标对齐，任务栏歌词没了"。多问一句 `IsWindow` 最省事。
pub fn alive() -> bool {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(HWND(raw as _)).as_bool() }
}

/// 现在还挂在当前那个任务栏下面吗？
///
/// explorer 重启以后 `Shell_TrayWnd` 会换一个句柄，我们如果还挂旧的父窗口上，
/// 窗口就"存在但不可见"。这种情况下重新 `SetParent` 一次就能回来。
pub fn attached() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetParent};
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    unsafe {
        let Ok(tb) = FindWindowW(w!("Shell_TrayWnd"), None) else {
            return false;
        };
        GetParent(HWND(raw as _)).unwrap_or_default() == tb
    }
}

/// 重新挂一次父窗口（任务栏换了新句柄时用）
pub fn reattach() {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    attach_to_taskbar(HWND(raw as _));
    request_draw();
}

/// 彻底拆掉：销毁窗口、退出消息循环，线程里的 Direct2D 设备、DIB 一起释放。
///
/// 只 hide 不拆的话那个渲染器和位图会一直挂着 —— 用户关掉任务栏歌词以后
/// 内存一点没降，就是这里没退。下次要用时 `ensure()` 会重新起线程建窗口。
pub fn shutdown() {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw as _);
        let _ = ShowWindow(hwnd, SW_HIDE);
        // 直接 DestroyWindow：WM_DESTROY 里会 PostQuitMessage，线程自己收尾
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
    }
    // 等线程真的退出（它退出时才把 SPAWNED 置回 false），最多等 200ms ——
    // 否则紧接着重新开启会看到 SPAWNED 还是 true、窗口却没建出来
    for _ in 0..20 {
        if HWND_RAW.load(Ordering::Relaxed) == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把 DIB 存成 32bpp top-down BMP，方便肉眼看效果（BMP 头 14+40 字节）
    fn save_bmp(path: &str, ptr: *const u8, w: i32, h: i32) -> std::io::Result<()> {
        use std::io::Write;
        let stride = w * 4;
        let image_size = stride * h;
        let mut f = std::fs::File::create(path)?;
        let mut head: Vec<u8> = Vec::new();
        head.extend_from_slice(b"BM");
        head.extend_from_slice(&((14 + 40 + image_size) as u32).to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        head.extend_from_slice(&((14 + 40) as u32).to_le_bytes());
        head.extend_from_slice(&40u32.to_le_bytes());
        head.extend_from_slice(&w.to_le_bytes());
        head.extend_from_slice(&(-h).to_le_bytes());
        head.extend_from_slice(&1u16.to_le_bytes());
        head.extend_from_slice(&32u16.to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        head.extend_from_slice(&(image_size as u32).to_le_bytes());
        head.extend_from_slice(&2835i32.to_le_bytes());
        head.extend_from_slice(&2835i32.to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        f.write_all(&head)?;
        f.write_all(unsafe { std::slice::from_raw_parts(ptr, image_size as usize) })?;
        Ok(())
    }

    /// 先空跑一帧：第一次渲染要建 render target、DIB、加载字体（实测 300ms+），
    /// 不预热的话后面按"动画开始时刻"算出来的进度会直接被推到底。
    fn warm(r: &mut Renderer) {
        let f = mk_frame("预热", 0, 2, false);
        r.render(&f, f.w, f.h).expect("预热渲染");
    }

    fn mk_frame(text: &str, align: u8, scroll: u8, debug: bool) -> Frame {
        let mut f = Frame::default();
        f.text = text.into();
        f.visible = true;
        f.w = 420;
        f.h = 32;
        f.style.font_size = 13.0;
        f.style.font_weight = 500;
        f.style.color = 0xFFFF_FFFF;
        f.style.align = align;
        f.style.scroll = scroll;
        f.style.debug = debug;
        f.anim_at = Some(Instant::now());
        f
    }

    /// 不透明像素数：用来确认"确实画出字了"，而不是一片空
    fn ink(ptr: *const u8, w: i32, h: i32) -> usize {
        let n = (w * h) as usize;
        let px = unsafe { std::slice::from_raw_parts(ptr, n * 4) };
        (0..n).filter(|i| px[i * 4 + 3] > 40).count()
    }

    /// 最右侧有字的那一列（判断"这句到底占了多宽"）。
    ///
    /// 看的是 **alpha** 而不是 RGB：预乘 alpha 的像素在淡入淡出时
    /// RGB 会跟着一起变小（alpha 0.4 的纯白存成 102,102,102），
    /// 拿 RGB 判断会把"正在淡出"的字当成没画出来。
    fn rightmost_ink(ptr: *const u8, w: i32, h: i32) -> i32 {
        let px = unsafe { std::slice::from_raw_parts(ptr, (w * h) as usize * 4) };
        for x in (0..w).rev() {
            for y in 0..h {
                let i = ((y * w + x) * 4) as usize;
                if px[i + 3] > 40 {
                    return x;
                }
            }
        }
        -1
    }

    /// 淡入必须是"旧句先走、新句再来"，不能两句叠在同一个位置一起淡。
    ///
    /// 这里旧句很短、新句很长：动画前半段画面上只该有那句短的，
    /// 后半段只该有长的那句。交叉淡入时前半段就会看到长句，也就是用户报的
    /// "下一句先出来、上一句才消失"。
    #[test]
    fn fade_is_sequential_not_crossfade() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let (w, h) = (420, 32);

        // 前半段（p≈0.30）：新的长句还不该出现，只看得见旧的那两个字
        let mut f = mk_frame("新的一句特别特别长的歌词内容在这里", 0, 2, false);
        f.prev = "短".into();
        f.anim_at = Some(Instant::now() - std::time::Duration::from_millis((ANIM_MS * 0.3) as u64));
        r.render(&f, w, h).expect("渲染");
        let right = rightmost_ink(r.dib_ptr, w, h);
        assert!(right >= 0, "前半段什么都没画出来");
        assert!(right < 80, "淡出阶段不该看见新句子（最右墨迹 {right}px）");
        let _ = save_bmp("target/tray-test-fade-out.bmp", r.dib_ptr, w, h);

        // 后半段（p≈0.85）：旧句已经走完，只剩新的长句
        let mut f2 = mk_frame("新的一句特别特别长的歌词内容在这里", 0, 2, false);
        f2.prev = "短".into();
        f2.anim_at =
            Some(Instant::now() - std::time::Duration::from_millis((ANIM_MS * 0.85) as u64));
        r.render(&f2, w, h).expect("渲染");
        let right2 = rightmost_ink(r.dib_ptr, w, h);
        assert!(right2 > 200, "淡入阶段新句子没画出来（最右墨迹 {right2}px）");
        let _ = save_bmp("target/tray-test-fade-in.bmp", r.dib_ptr, w, h);
    }

    /// 滑动方向：中段从"上半屏还是下半屏"就能看出新句是从哪边推进来的
    #[test]
    fn slide_directions_move_new_line() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let (w, h) = (420, 32);
        // dir 0 = 向上（新句从下面来，中段在下半屏）；dir 1 = 向下（在上半屏）
        for (dir, want_low) in [(0u8, true), (1u8, false)] {
            // 旧句很短、放在左边，右半屏只会有新句，方便单独量它的位置
            let mut f = mk_frame("这是一句要滑进来的很长很长的歌词内容，长到右半屏也有字", 0, 2, false);
            f.prev = "短".into();
            f.style.anim = 1;
            f.style.anim_dir = dir;
            f.anim_at = Some(Instant::now() - std::time::Duration::from_millis(ANIM_MS as u64 / 2));
            r.render(&f, w, h).expect("渲染");
            let px = unsafe { std::slice::from_raw_parts(r.dib_ptr, (w * h) as usize * 4) };
            let (mut sum, mut n) = (0i64, 0i64);
            for x in (w / 2)..(w / 2 + 80) {
                for y in 0..h {
                    let i = ((y * w + x) * 4) as usize;
                    // 同样看 alpha：动画中段新句子的不透明度只有一半
                    if px[i + 3] > 40 {
                        sum += y as i64;
                        n += 1;
                    }
                }
            }
            assert!(n > 20, "方向 {dir}：新句子没画出来");
            let mid = sum / n;
            if want_low {
                assert!(mid > h as i64 / 2, "向上时新句子中段该在下半屏，实测 y={mid}");
            } else {
                assert!(mid < h as i64 / 2, "向下时新句子中段该在上半屏，实测 y={mid}");
            }
            let _ = save_bmp(&format!("target/tray-test-slide-{dir}.bmp"), r.dib_ptr, w, h);
        }
    }

    /// 只统计某一段纵向范围内的不透明像素（判断"哪一行有字"）
    fn ink_rows(ptr: *const u8, w: i32, y0: i32, y1: i32) -> usize {
        let px = unsafe { std::slice::from_raw_parts(ptr, (w * y1) as usize * 4) };
        let mut n = 0usize;
        for y in y0..y1 {
            for x in 0..w {
                if px[((y * w + x) * 4 + 3) as usize] > 40 {
                    n += 1;
                }
            }
        }
        n
    }

    /// 双行模式下**两行要一起动**。
    ///
    /// 只让第一行动、第二行直接跳过去，看着就是上下错开。这里在淡入的前半段
    /// （旧句淡出、新句还没出来）检查第二行也处在淡出状态，而不是已经换成新内容。
    #[test]
    fn second_line_animates_with_first() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let (w, h) = (420, 40);

        let mut base = Frame::default();
        base.visible = true;
        base.w = w;
        base.h = h;
        base.style.lines = 2;
        base.style.scroll = 2;
        base.style.anim = 0; // 淡入
        base.style.font_size = 13.0;
        base.style.color = 0xFFFF_FFFF;
        base.text = "新的这一句歌词内容".into();
        base.second = "第二行也要跟着动起来才行".into();
        base.anim_at = Some(Instant::now());

        // 静止态：两行都画全，量一下下半行的墨迹作为基准
        base.prev.clear();
        base.prev_second.clear();
        r.render(&base, w, h).expect("渲染");
        let full = ink_rows(r.dib_ptr, w, h / 2, h);
        assert!(full > 100, "第二行没画出来（墨迹 {full}）");

        // 动画前半段（p≈0.30）：旧内容在淡出，新内容还没进来 —— 两行都该变淡
        let mut f = base.clone();
        f.prev = "旧的这一句".into();
        f.prev_second = "旧的第二行".into();
        f.anim_at =
            Some(Instant::now() - std::time::Duration::from_millis((ANIM_MS * 0.30) as u64));
        r.render(&f, w, h).expect("渲染");
        let mid = ink_rows(r.dib_ptr, w, h / 2, h);
        let _ = save_bmp("target/tray-test-double-anim.bmp", r.dib_ptr, w, h);
        assert!(
            mid < full,
            "第二行没跟着动（前半段墨迹 {mid}，静止 {full}）"
        );
    }

    /// 封面 + 歌名 / 歌手：封面要有圆角、歌名那块要独占整条高度。
    /// 这个用例主要是把人眼要看的那一帧存下来（`target/tray-test-cover.bmp`）。
    #[test]
    fn renders_cover_and_info() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        // 一张纯色"封面"，够用来看圆角和尺寸
        let px: Vec<u8> = (0..48 * 48)
            .flat_map(|_| vec![240u8, 120, 60, 255])
            .collect();
        set_cover(48, 48, px);

        let mut f = mk_frame("这一句是歌词", 0, 2, false);
        f.style.cover = true;
        f.style.lines = 2;
        f.text = "这一句是歌词".into();
        f.second = "下一句在这里".into();
        f.title = "歌名".into();
        f.artist = "歌手".into();
        f.anim_at = None;
        let (w, h) = (420, 40);
        r.render(&f, w, h).expect("渲染");
        assert!(ink(r.dib_ptr, w, h) > 200, "没画出东西");
        let _ = save_bmp("target/tray-test-cover.bmp", r.dib_ptr, w, h);
        clear_cover();
    }

    /// 悬停出来的媒体控件：三个按钮挤在一起、带圆角底色，悬停那一格亮一点
    /// 歌名 / 歌手可以摆右边（`info_pos = 2`）：字要落在右侧，
    /// 左侧留给歌词，两边不能压在一起。
    #[test]
    fn info_block_follows_position() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let mut f = mk_frame("左边是歌词", 0, 2, false);
        f.title = "歌名".into();
        f.artist = "歌手".into();
        f.style.info_pos = 2;
        f.anim_at = None;
        let (w, h) = (420, 40);
        r.render(&f, w, h).expect("渲染");
        let left = ink_rows(r.dib_ptr, w, 0, h);
        // 右半边（w*2/3 之后）应该有字，左极左（前 40px）不该有
        let px = unsafe { std::slice::from_raw_parts(r.dib_ptr, (w * h) as usize * 4) };
        let mut right_ink = 0usize;
        for y in 0..h {
            for x in (w * 2 / 3)..w {
                if px[((y * w + x) * 4 + 3) as usize] > 40 {
                    right_ink += 1;
                }
            }
        }
        assert!(left > 0, "整帧没有内容");
        assert!(right_ink > 20, "信息块没摆到右边（右半墨迹 {right_ink}）");
        let _ = save_bmp("target/tray-test-info-right.bmp", r.dib_ptr, w, h);
    }

    #[test]
    fn renders_media_strip() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let mut f = mk_frame("这一句是歌词", 0, 2, false);
        f.style.media = true;
        f.hot = true;
        f.anim_at = None;
        let (w, h) = (420, 40);
        // 光标停在中间那个按钮上
        MEDIA_GEOM.lock().unwrap().replace((0.0, 0.0));
        r.render(&f, w, h).expect("渲染");
        let g = *MEDIA_GEOM.lock().unwrap();
        if let Some((x0, sw)) = g {
            if sw > 1.0 {
                set_media_hit(Some(1), 1);
                let _ = x0;
            }
        }
        r.render(&f, w, h).expect("渲染");
        assert!(ink(r.dib_ptr, w, h) > 100, "控件没画出来");
        let _ = save_bmp("target/tray-test-media.bmp", r.dib_ptr, w, h);
        set_media_hit(None, 0);
    }

    #[test]
    fn renders_left_aligned_line() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        let f = mk_frame("当旋律响起 我们都在这里", 0, 0, false);
        let (w, h) = (f.w, f.h);
        r.render(&f, w, h).expect("渲染");
        let painted = ink(r.dib_ptr, w, h);
        assert!(painted > 200, "字没画出来（不透明像素 {painted}）");
        let _ = save_bmp("target/tray-test-left.bmp", r.dib_ptr, w, h);
    }

    #[test]
    fn renders_center_and_debug() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        let f = mk_frame("居中 + 预览底色", 1, 0, true);
        let (w, h) = (f.w, f.h);
        r.render(&f, w, h).expect("渲染");
        assert!(ink(r.dib_ptr, w, h) > 200);
        let _ = save_bmp("target/tray-test-center.bmp", r.dib_ptr, w, h);
    }

    #[test]
    fn renders_shrunk_long_line() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        let f = mk_frame(
            "这是一句特别特别长的歌词，长到必须缩字号才放得下，否则就会超出最大宽度被裁掉",
            0,
            2,
            true,
        );
        let (w, h) = (f.w, f.h);
        r.render(&f, w, h).expect("渲染");
        assert!(ink(r.dib_ptr, w, h) > 200);
        let _ = save_bmp("target/tray-test-shrink.bmp", r.dib_ptr, w, h);
    }

    #[test]
    fn renders_ellipsis_line() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        let f = mk_frame(
            "这是一句特别特别长的歌词，长到必须用省略号收尾，否则就会超出最大宽度被裁掉",
            0,
            1,
            false,
        );
        let (w, h) = (f.w, f.h);
        r.render(&f, w, h).expect("渲染");
        assert!(ink(r.dib_ptr, w, h) > 200);
        let _ = save_bmp("target/tray-test-ellipsis.bmp", r.dib_ptr, w, h);
    }
}
