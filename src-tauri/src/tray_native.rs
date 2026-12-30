//! 任务栏歌词的原生窗口与自绘（B 方案）。
//!
//! 这是一个**嵌入任务栏的子窗口**（`SetParent(Shell_TrayWnd)` / `Shell_SecondaryTrayWnd`）：
//! - z-order 完全跟任务栏走，不再需要 `WS_EX_TOPMOST` 和补置顶，也不会被任务栏/开始菜单
//!   盖住或盖住它们；
//! - 子窗口会被 explorer 当成自己的控件：右键任务栏 / UIA 遍历时 explorer 会向子窗口发
//!   `WM_GETOBJECT`，必须直接回 0 让它跳过（否则 explorer 会「崩溃」重启）；再配
//!   `WS_EX_NOPARENTNOTIFY`、`WM_MOUSEACTIVATE → MA_NOACTIVATE`、不抢焦点、重活不留窗口线程；
//! - 顺序有讲究：`WS_EX_LAYERED` 建窗时就给（挂上父后改扩展样式会失败），
//!   再 `WS_CHILD` → `SetParent` → 回验 `GetParent`；
//! - 坐标走任务栏客户区（`UpdateLayeredWindow` 前用 `ScreenToClient(parent)` 换算）；
//! - `SetParent` 失败时自动降级成 **owned 顶层窗口**（owner = 任务栏 + `HWND_TOPMOST`
//!   只在任务栏成为前景时事件驱动补一次置顶，不做轮询）；
//! - explorer 重启销毁任务栏时子窗口跟着销毁，守护线程会重建并重新嵌入。
//!
//! 内容是 Direct2D + DirectWrite 画到一块 32bpp DIB 上，再用 `UpdateLayeredWindow`
//! 提交（分层窗口 + per-pixel alpha 唯一做法）。没有 WebView2，整个窗口几 MB。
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
    ID2D1StrokeStyle, D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteObject, GetDC, MonitorFromPoint, MonitorFromWindow,
    ReleaseDC, ScreenToClient, SelectObject, ValidateRect, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW, FindWindowW,
    GetClassNameW, GetMessageW, GetParent, GetWindow, GetWindowLongPtrW, IsWindow, KillTimer,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetParent, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    EVENT_SYSTEM_FOREGROUND, GWLP_HWNDPARENT, GWL_EXSTYLE, GWL_STYLE, GW_HWNDPREV, GW_OWNER, HTCLIENT, HTTRANSPARENT,
    HWND_TOPMOST, HWND_TOP, IDC_ARROW, IDC_HAND, LoadCursorW, MA_NOACTIVATE, MSG, SetCursor,
    SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOACTIVATE, SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER,
    SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
    WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE,
    WM_NCHITTEST, WM_PAINT, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOPARENTNOTIFY, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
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
    /// 是否画整条的圆角底色
    pub backdrop: bool,
    /// 底色 0xAARRGGBB
    pub backdrop_color: u32,
    /// 底色只在鼠标悬停到这一条上时显示
    pub backdrop_hover: bool,
    /// 底色不透明度 0..1
    pub backdrop_opacity: f32,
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
            backdrop: false,
            backdrop_color: 0xFF16_161A,
            backdrop_hover: false,
            backdrop_opacity: 0.88,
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
    /// 窗口在屏幕上的位置与尺寸（物理像素）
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
                // smootherstep（五次曲线）：起手、收尾的速度和加速度都为 0，
                // 比 smoothstep 少一点"起停一顿"。
                // 必须保证 f(0.5)=0.5 —— 淡入淡出是按 0.5 分成两段画的。
                // 用秒的浮点算（以前 as_millis 取整，1ms 一跳，高刷下能看出台阶）。
                let x = (t.elapsed().as_secs_f32() * 1000.0 / ANIM_MS).clamp(0.0, 1.0);
                x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
            }
            None => 1.0,
        }
    }
}

static FRAME: Mutex<Option<Frame>> = Mutex::new(None);
/// 窗口句柄；0 = 还没建
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
/// 当前是不是嵌入任务栏的子窗口（true = WS_CHILD 嵌在任务栏里；
/// false = SetParent 失败时降级成的 owned 顶层窗口）
static EMBED: AtomicBool = AtomicBool::new(false);
/// 当前挂着的任务栏句柄；0 = 还没挂
static TASKBAR_RAW: AtomicIsize = AtomicIsize::new(0);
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
/// 当前是否在播放：媒体控件的第二个按钮据此画 ▶ 或 ⏸
static MEDIA_PLAYING: AtomicBool = AtomicBool::new(false);
/// 光标进入窗口的时刻（停留够久才切到媒体控件）
static HOVER_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// 现在是不是"媒体控件"状态（只写/读这一个原子量，别处不必抢 FRAME）
static HOT_NOW: AtomicBool = AtomicBool::new(false);
/// 光标现在在不在这一条的范围里（底色「仅悬停显示」和鼠标离开的宽限判定用）
static CURSOR_OVER: AtomicBool = AtomicBool::new(false);
/// 光标离开这一条的时刻：离开后的一小段时间内仍算"可点"，误滑出去马上回来
/// 不用重新等停留延迟 / 媒体控件也不用重新等 300ms。
static HOVER_LEAVE_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// 媒体控件三个按钮的悬停 / 按下状态。
/// 值 = 序号（0..2）+ 状态（0 无 / 1 悬停 / 2 按下 ×10），-1 = 没有
static MEDIA_HIT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// 手上这一拍左键是不是按着（用于"按下 → 抬起"判定）
#[derive(Clone, Copy)]
struct MediaGeom {
    /// 控件组左上角
    x0: f32,
    top: f32,
    /// 每个按钮是正方形，边长 btn
    btn: f32,
    gap: f32,
}
/// 媒体控件这一帧的几何（窗口内物理像素）。命中判定必须按它来：
/// 以前拿整条 strip 三等分，和按钮之间那几像素的间隙对不上，会"按错键"。
static MEDIA_GEOM: Mutex<Option<MediaGeom>> = Mutex::new(None);
/// 鼠标轮询状态：按下落在哪个键上（抬起必须在同一个键上才算点击）
#[derive(Clone, Copy, Default)]
struct HoverState {
    press_zone: Option<u32>,
    was_down: bool,
}
static HOVER_STATE: Mutex<Option<HoverState>> = Mutex::new(None);

const WM_TRAY_REDRAW: u32 = WM_APP + 11;
/// 任务栏重新被激活时（点任务栏 / 开始菜单关闭回到任务栏）把它抬回任务栏上方
/// （只在降级顶层模式生效；嵌入模式 z-order 由任务栏保证，收到也忽略）
const WM_RAISE: u32 = WM_APP + 12;
/// 重新挂到（新的）任务栏上（在窗口线程里执行）
const WM_ATTACH: u32 = WM_APP + 13;
/// 优雅拆窗：先解父、恢复顶层样式再 DestroyWindow（在窗口线程里执行）
const WM_CLOSE_WINDOW: u32 = WM_APP + 14;
/// 检查有没有别的任务栏子窗口（XAML 内容桥）排到我们上面，有就重新 HWND_TOP
const WM_TOP_Z: u32 = WM_APP + 15;
const TIMER_ANIM: usize = 1;
/// 悬停 / 按键轮询：16ms 看一次光标和左键，够跟手
const TIMER_HOVER: usize = 2;
const HOVER_TICK_MS: u32 = 16;
/// 停留多久才算"要媒体控件"。以前是 1 秒，用户反馈太慢，压到 300ms
/// （人手移到上面本来就有一两百毫秒，太短会误触）
const HOT_DELAY_MS: f32 = 300.0;
/// 光标离开后的宽限（毫秒）：这段时间内回来仍保持控件 / 可点
const HOT_GRACE_MS: f32 = 600.0;
/// 动画帧约 90Hz：WM_TIMER 有 1~3ms 的调度抖动，卡着 16ms 会时不时错过 60Hz 的
/// 一次刷新看着就顿一下；11ms 的间隔能保证每次屏幕刷新前都有一帧新的。
const FRAME_MS: u32 = 11;
/// 两个常驻定时器的开关标记：只在 false→true / true→false 时调 SetTimer / KillTimer。
/// **不能每帧都 SetTimer**：对同一个 id 重复 SetTimer 会把到期时间重新往后推。
/// 悬停 / 按键轮询默认 16ms 一次，只做光标命中与按键状态判定。
static HOVER_TIMER_ON: AtomicBool = AtomicBool::new(false);
static ANIM_TIMER_ON: AtomicBool = AtomicBool::new(false);
/// 换句动画时长（毫秒）
const ANIM_MS: f32 = 240.0;
/// 来回滚一个周期（毫秒）
const MARQUEE_MS: f32 = 12_000.0;

/// 底色该不该画、画多不透明：关掉或「仅悬停」且光标不在时返回 None
fn backdrop_alpha(style: &Style, cursor_over: bool) -> Option<f32> {
    if !style.backdrop || (style.backdrop_hover && !cursor_over) {
        return None;
    }
    Some(style.backdrop_opacity.clamp(0.0, 1.0))
}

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

/// 填充一个圆角矩形（任意颜色）
fn fill_round_color(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    radius: f32,
    color: D2D1_COLOR_F,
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
        brush.SetColor(&color as *const _);
        let _ = rt.FillRoundedRectangle(&rect as *const _, brush);
    }
}

/// 圆角矩形描边（线宽居中于路径，所以内缩半个线宽让边贴着框里侧）
fn stroke_round(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    radius: f32,
    color: D2D1_COLOR_F,
    width: f32,
) {
    if r - l <= 2.0 || b - t <= 2.0 {
        return;
    }
    let hw = width / 2.0;
    let rect = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: l + hw,
            top: t + hw,
            right: r - hw,
            bottom: b - hw,
        },
        radiusX: (radius - hw).max(0.0),
        radiusY: (radius - hw).max(0.0),
    };
    unsafe {
        brush.SetColor(&color as *const _);
        let _ = rt.DrawRoundedRectangle(&rect as *const _, brush, width, None::<&ID2D1StrokeStyle>);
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
    /// 文字 layout 缓存：换句动画每帧都要画新旧两行，每帧重新 shaping 是主要卡顿源。
    /// key = (文字, 行高, 字号×10, 粗细)。换字体 / 字号时候选失效（见 format_for）。
    layouts: Vec<LayoutCache>,
    /// 媒体控件是否在上一次绘制里出现（用于重置按钮过渡进度）
    media_on: bool,
    /// 三个按钮的过渡进度：0 = 常态，1 = 悬停，2 = 按下（连续取值，绘制时插值）
    btn_anim: [f32; 3],
    /// 上一帧绘制控件的时刻（算过渡的 dt）
    media_at: Option<Instant>,
    mem_dc: HDC,
    bitmap: HGDIOBJ,
    old_bitmap: HGDIOBJ,
    dib_ptr: *mut u8,
    dib_w: i32,
    dib_h: i32,
    /// 窗口是不是已经显示过
    shown: bool,
}

/// 一条缓存的文字排版
struct LayoutCache {
    text: String,
    row_h: i32,
    px10: i32,
    weight: i32,
    layout: IDWriteTextLayout,
    tw: f32,
}

/// 排版完的一行（超长处理之后的结果）
struct Fitted {
    layout: IDWriteTextLayout,
    tw: f32,
    /// 横向滚动还有多少余量（0 = 不滚）
    marquee: f32,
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
                layouts: Vec::new(),
                media_on: false,
                btn_anim: [0.0; 3],
                media_at: None,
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
            // 字体 / 字号 / 粗细 变了：旧 layout 是用旧 format 排的，全部作废
            self.layouts.clear();
            Some(fmt)
        }
    }

    fn make_layout(&mut self, st: &Style, text: &str, h: i32, px: f32) -> Option<(IDWriteTextLayout, f32)> {
        // 先走 format_for：字体 / 字号变了它会清掉旧 layout 缓存
        let fmt = self.format_for(st, px)?;
        let px10 = (px * 10.0).round() as i32;
        // 同一个 (文字, 行高, 字号, 粗细) 直接复用上一次的 layout
        if let Some(c) = self
            .layouts
            .iter()
            .find(|c| c.text == text && c.row_h == h && c.px10 == px10 && c.weight == st.font_weight)
        {
            return Some((c.layout.clone(), c.tw));
        }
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
            if self.layouts.len() >= 32 {
                self.layouts.remove(0);
            }
            self.layouts.push(LayoutCache {
                text: text.to_string(),
                row_h: h,
                px10,
                weight: st.font_weight,
                layout: layout.clone(),
                tw,
            });
            Some((layout, tw))
        }
    }

    fn paint(&mut self, hwnd: HWND, f: &Frame) -> Result<PaintOut, String> {
        let (w, h) = (f.w.max(16), f.h.max(8));
        let out = self.render(f, w, h)?;
        // 还没挂上任务栏（explorer 正在重启）：先别提交/显示，
        // 否则会以顶层窗口的样子闪在屏幕上，等挂上父窗口反而排到任务栏内容后面
        if TASKBAR_RAW.load(Ordering::Relaxed) == 0 {
            return Ok(out);
        }

        // 提交（一次调用同时完成位置、尺寸、内容）
        unsafe {
            // 嵌入任务栏（子窗口）时 UpdateLayeredWindow 的坐标是**父客户区坐标**，
            // 顶层降级模式才是屏幕坐标。Frame 里一直存屏幕坐标，这里按模式换算。
            let mut dst = POINT { x: f.x, y: f.y };
            let embedded = EMBED.load(Ordering::Relaxed);
            if embedded {
                if let Ok(parent) = GetParent(hwnd) {
                    if !parent.0.is_null() {
                        let _ = ScreenToClient(parent, &mut dst);
                    }
                }
            }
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
                // 只有顶层降级模式需要补置顶；嵌入子窗口的 z-order 由任务栏保证
                if !embedded {
                    raise_above_taskbar(hwnd);
                }
                // 首帧上屏记一条：出问题时能分清"窗口没建"和"建了但没画出来"
                crate::logbuf::info(&format!(
                    "任务栏歌词：首帧已提交 {w}x{h}px（窗口内 {},{})",
                    dst.x, dst.y
                ));
            }
            // 嵌入模式：每次提交都确认自己还在任务栏子窗口最上面（XAML 内容桥会被 explorer 抬高）
            ensure_top(hwnd);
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
        // Win11 风格的整条底板：深色半透明圆角块 + 细描边（浅色任务栏上按字色反过来）
        self.draw_backdrop(rt, f, w, h);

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
        // 即使当前句没有歌词（前奏 / 间奏）也换：任务栏歌词还在显示，
        // 用户悬停就是要控制播放。
        if f.hot && f.style.media {
            return self.draw_media(rt, f, left, right, h);
        }
        // 这次没有画控件：按钮过渡进度归零，下次出现时从常态重新开始
        self.media_on = false;
        self.media_at = None;
        self.btn_anim = [0.0; 3];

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
            let px_info = (base * 0.92).min(row_h as f32 * 0.80).max(6.0);
            let need = self
                .measure(
                    &f.style,
                    if title.len() >= artist.len() { title } else { artist },
                    h,
                    px_info,
                )
                .max(self.measure(&f.style, title, h, px_info))
                .max(self.measure(&f.style, artist, h, px_info))
                + gap;
            // 最多让这一块占六成宽，剩下的必须留给歌词
            let info_w = need.min(((right - left) * 0.6).max(0.0));
            if info_w > 12.0 {
                let a = if info_right { right - info_w } else { left };
                let text_a = a;
                let text_b = a + info_w - gap;
                if both {
                    self.draw_plain(rt, f, title, text_a, text_b, row_h, 0.0, px_info, 0.72)?;
                    self.draw_plain(
                        rt,
                        f,
                        artist,
                        text_a,
                        text_b,
                        row_h,
                        row_h as f32,
                        px_info * 0.92,
                        0.56,
                    )?;
                } else {
                    let only = if title.is_empty() { artist } else { title };
                    let px = (base * 0.92).min(h as f32 * 0.58).max(6.0);
                    self.draw_plain(rt, f, only, text_a, text_b, h, 0.0, px, 0.68)?;
                }
                if info_right {
                    right = a - gap;
                } else {
                    left = a + info_w;
                }
            }
        }
        if right - left < 16.0 {
            return Ok(PaintOut { marquee: 0.0, animating: false });
        }

        // 双行：上下各占一半，两行当成**一整块**一起换（见 draw_double）
        if f.style.lines == 2 && !f.second.trim().is_empty() {
            return self.draw_double(rt, f, left, right, h, base);
        }
        // 单行
        self.draw_line(rt, f, &f.text, &f.prev, left, right, h, 0.0, base, 1.0, true)
    }

    /// 量一段文字的宽度（跟 `draw_line` 用同一套排版参数）
    fn measure(&mut self, st: &Style, text: &str, h: i32, px: f32) -> f32 {
        match self.make_layout(st, text, h, px) {
            Some((_, tw)) => tw,
            None => 0.0,
        }
    }

    /// 整条歌词的底板：Win11 浮层那种圆角块 + 1px 淡描边。
    ///
    /// 开关和颜色都由设置决定（`style.backdrop / backdrop_color`）。描边按底色亮度
    /// 自动选黑白：深底配白边、亮底配黑边，换什么底色都有一圈轮廓。
    fn draw_backdrop(&mut self, rt: &ID2D1RenderTarget, f: &Frame, w: i32, h: i32) {
        let text = argb(f.style.color);
        if self.brush.is_none() {
            let c = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            self.brush = unsafe { rt.CreateSolidColorBrush(&c as *const _, None).ok() };
        }
        let Some(brush) = self.brush.clone() else { return };
        let radius = ((h as f32 - 4.0) * 0.24).clamp(4.0, 12.0);
        let (l, t, r, b) = (1.0, 1.0, w as f32 - 1.0, h as f32 - 1.0);
        if let Some(alpha) = backdrop_alpha(&f.style, CURSOR_OVER.load(Ordering::Relaxed)) {
            let bg = argb(f.style.backdrop_color);
            let lum = 0.299 * bg.r + 0.587 * bg.g + 0.114 * bg.b;
            let fill = D2D1_COLOR_F { r: bg.r, g: bg.g, b: bg.b, a: alpha };
            let border = if lum >= 0.55 {
                D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.10 }
            } else {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }
            };
            fill_round_color(rt, &brush, l, t, r, b, radius, fill);
            stroke_round(rt, &brush, l, t, r, b, radius, border, 1.0);
        }
        if f.style.debug {
            // 「显示范围预览」：描一圈明显的边，方便看清这条占了多少位置
            let mark = D2D1_COLOR_F { r: text.r, g: text.g, b: text.b, a: 0.42 };
            stroke_round(rt, &brush, l, t, r, b, radius, mark, 1.0);
        }
    }

    /// 双行切换：两行作为一个整体一起动（上滑 / 淡入）。
    ///
    /// 以前两行各自只在自己的半行里滑：第一行的新句会滑进第二行的位置，
    /// 两层字叠在一起 —— 用户看到的就是"切换时歌词错位"。
    /// 现在整块按整条高度平移，两行间距不变；旧块和新块首尾相接。
    fn draw_double(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        left: f32,
        right: f32,
        h: i32,
        base: f32,
    ) -> Result<PaintOut, String> {
        let row_h = (h / 2).max(10);
        let px1 = (base * 0.92).min(row_h as f32 * 0.80).max(6.0);
        let px2 = (px1 * 0.90).max(6.0);
        let p = if f.style.anim == 2 { 1.0 } else { f.anim_p() };
        let has_prev = !f.prev.trim().is_empty() || !f.prev_second.trim().is_empty();
        let animating = f.style.anim != 2 && p < 1.0 && has_prev;
        // 第二行是"下一句"时，旧第二行和新第一行是同一句 —— 才能滚一格无缝衔接
        let roll_one_line = !f.prev_second.trim().is_empty()
            && f.prev_second.trim() == f.text.trim()
            && !f.prev.trim().is_empty();
        let wf = (right - left).max(8.0);
        let gh = h as f32;
        let mut out_m = 0.0f32;

        if !animating {
            out_m = out_m.max(self.draw_group(
                rt, f, &f.text, &f.second, left, right, row_h, px1, px2, 0.0, 0.0, 1.0,
            )?);
        } else if f.style.anim == 0 {
            // 淡入：依次"旧块淡出 → 新块淡入"，同一位置不叠两层字
            let old_a = (1.0 - p / 0.5).clamp(0.0, 1.0);
            let new_a = ((p - 0.42) / 0.58).clamp(0.0, 1.0);
            if old_a > 0.01 && has_prev {
                out_m = out_m.max(self.draw_group(
                    rt, f, &f.prev, &f.prev_second, left, right, row_h, px1, px2, 0.0, 0.0, old_a,
                )?);
            }
            if new_a > 0.01 {
                out_m = out_m.max(self.draw_group(
                    rt, f, &f.text, &f.second, left, right, row_h, px1, px2, 0.0, 0.0, new_a,
                )?);
            }
        } else if f.style.anim_dir == 0 && roll_one_line {
            // 双行向上滚动一格：旧第二行就是新第一行（第二行显示的是下一句）。
            // 轨道上只有三行在移动：旧第一行滚出去、新第一行从第二行位置升上来、
            // 新第二行从下面进来。始终只滚一个行高 —— 这是双行的正常切换逻辑，
            // 而不是两行一起滑走换成另外两行。
            let clip = D2D_RECT_F { left, top: 0.0, right, bottom: gh };
            unsafe {
                let _ = rt.PushAxisAlignedClip(&clip as *const _, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            // 旧第一行向上滚出
            if !f.prev.trim().is_empty() {
                out_m = out_m.max(self.draw_static_line(
                    rt, f, &f.prev, left, right, row_h, -row_h as f32 * p, px1, 0.0, 1.0,
                )?);
            }
            // 新第一行（原第二行）升上来：从 0.66 过渡到正常亮度，位置从第二行到第一行
            let a1 = 0.66 + 0.34 * p;
            out_m = out_m.max(self.draw_static_line(
                rt, f, &f.text, left, right, row_h, row_h as f32 * (1.0 - p), px1, 0.0, a1,
            )?);
            // 新第二行从窗口下方进入
            if !f.second.trim().is_empty() {
                out_m = out_m.max(self.draw_static_line(
                    rt, f, &f.second, left, right, row_h, row_h as f32 * (2.0 - p), px2, 0.0, 0.66,
                )?);
            }
            unsafe {
                let _ = rt.PopAxisAlignedClip();
            }
        } else {
            // 其他情况（翻译作第二行 / 向下 / 左右）：整块走，两行用同一个位移
            let (odx, ody, ndx, ndy) = match f.style.anim_dir {
                1 => (0.0, gh * p, 0.0, -gh * (1.0 - p)), // 向下
                2 => (-wf * p, 0.0, wf * (1.0 - p), 0.0), // 向左
                3 => (wf * p, 0.0, -wf * (1.0 - p), 0.0), // 向右
                _ => (0.0, -gh * p, 0.0, gh * (1.0 - p)), // 向上
            };
            let clip = D2D_RECT_F { left, top: 0.0, right, bottom: gh };
            unsafe {
                let _ = rt.PushAxisAlignedClip(&clip as *const _, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            if has_prev {
                out_m = out_m.max(self.draw_group(
                    rt, f, &f.prev, &f.prev_second, left, right, row_h, px1, px2, odx, ody,
                    1.0 - p,
                )?);
            }
            out_m = out_m.max(self.draw_group(
                rt, f, &f.text, &f.second, left, right, row_h, px1, px2, ndx, ndy, p,
            )?);
            unsafe {
                let _ = rt.PopAxisAlignedClip();
            }
        }
        Ok(PaintOut { marquee: out_m, animating })
    }

    /// 画一组（最多两行）静态内容，整体偏移 (dx, dy)、整体透明度 alpha
    #[allow(clippy::too_many_arguments)]
    fn draw_group(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        first: &str,
        second: &str,
        left: f32,
        right: f32,
        row_h: i32,
        px1: f32,
        px2: f32,
        dx: f32,
        dy: f32,
        alpha: f32,
    ) -> Result<f32, String> {
        let mut m = self.draw_static_line(
            rt, f, first, left, right, row_h, dy, px1, dx, alpha,
        )?;
        if !second.trim().is_empty() {
            m = m.max(self.draw_static_line(
                rt,
                f,
                second,
                left,
                right,
                row_h,
                dy + row_h as f32,
                px2,
                dx,
                alpha * 0.66,
            )?);
        }
        Ok(m)
    }

    /// 画一行静态文字（带超长处理，不做换句动画）。返回横向滚动余量。
    #[allow(clippy::too_many_arguments)]
    fn draw_static_line(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        text: &str,
        left: f32,
        right: f32,
        row_h: i32,
        y_off: f32,
        px: f32,
        x_off: f32,
        alpha: f32,
    ) -> Result<f32, String> {
        let avail = (right - left).max(8.0);
        let fit = self.fit_line(f, text, avail, row_h, px).ok_or("排版失败")?;
        self.paint_line(rt, f, &fit, left, right, row_h, y_off, x_off, alpha)?;
        Ok(fit.marquee)
    }

    /// 超长处理：按设置缩字号 / 加省略号 / 留出滚动余量
    fn fit_line(
        &mut self,
        f: &Frame,
        text: &str,
        avail: f32,
        row_h: i32,
        base_px: f32,
    ) -> Option<Fitted> {
        let text = if text.is_empty() { " " } else { text };
        let (mut layout, mut tw) = self.make_layout(&f.style, text, row_h, base_px)?;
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
                let (l2, t2) = self.make_layout(&f.style, text, row_h, font_px)?;
                layout = l2;
                tw = t2;
                if tw <= avail {
                    break;
                }
            }
        }

        // 缩到下限还放不下、或者本来就是省略号模式：截断加省略号
        if f.style.scroll != 0 && tw > avail {
            let mut lo = 0usize;
            let mut hi = text.chars().count();
            let mut best = String::from("…");
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                let cut: String = text.chars().take(mid).collect::<String>() + "…";
                let (_, cw) = self.make_layout(&f.style, &cut, row_h, font_px)?;
                if cw <= avail {
                    best = cut;
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let (l3, t3) = self.make_layout(&f.style, &best, row_h, font_px)?;
            layout = l3;
            tw = t3;
        }

        let marquee = if f.style.scroll == 0 && tw > avail {
            tw - avail
        } else {
            0.0
        };
        Some(Fitted { layout, tw, marquee })
    }

    /// 把排好的那一行画上去（阴影 + 本色；横向滚动 / 对齐 / 整体偏移都在这里）
    #[allow(clippy::too_many_arguments)]
    fn paint_line(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        fit: &Fitted,
        left: f32,
        right: f32,
        _row_h: i32,
        y_off: f32,
        x_off: f32,
        alpha: f32,
    ) -> Result<(), String> {
        let avail = (right - left).max(8.0);
        let color = argb(f.style.color);
        if self.brush.is_none() {
            self.brush = unsafe { rt.CreateSolidColorBrush(&color as *const _, None).ok() };
        }
        let brush = self.brush.clone().ok_or("画刷创建失败")?;

        // 滚动偏移：余弦往返，两端自然停顿
        let dx = if fit.marquee > 0.5 {
            let t = f.anim_at.map(|a| a.elapsed().as_millis() as f32).unwrap_or(0.0);
            let phase = (t % MARQUEE_MS) / MARQUEE_MS;
            let q = (1.0 - (phase * std::f32::consts::TAU).cos()) / 2.0;
            -fit.marquee * q
        } else {
            0.0
        };
        let start_x = if fit.marquee > 0.5 {
            left + dx
        } else {
            match f.style.align {
                2 => right - fit.tw,
                1 => left + (avail - fit.tw) / 2.0,
                _ => left,
            }
        } + x_off;

        unsafe {
            let k = alpha;
            // 淡影先画（压在字下面）：任务栏底色不确定，保证任何底色上都读得清
            let shadow = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.42 * k };
            brush.SetColor(&shadow as *const _);
            let _ = rt.DrawTextLayout(
                D2D_POINT_2F { x: start_x, y: y_off + 1.0 },
                &fit.layout,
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
                D2D_POINT_2F { x: start_x, y: y_off },
                &fit.layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        Ok(())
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
    /// 按钮按 Win11 的控件来做：正方形、小圆角、常态几乎透明，
    /// 悬停 / 按下一层淡白 + 一圈亮边，按下时图标再暗一点；
    /// 状态之间做 ~40ms 的插值过渡，不会"啪"一下跳变。
    ///
    /// 几何（每个键的精确矩形）缓存在 `MEDIA_GEOM`，命中判定按它算 ——
    /// 不再拿整条三等分（按钮之间有缝、上下有留白，三等分会判错键）。
    fn draw_media(
        &mut self,
        rt: &ID2D1RenderTarget,
        f: &Frame,
        left: f32,
        right: f32,
        h: i32,
    ) -> Result<PaintOut, String> {
        let scale = f.style.scale;
        let avail = right - left;
        if avail < 44.0 {
            return Ok(PaintOut { marquee: 0.0, animating: false });
        }
        let color = argb(f.style.color);
        if self.brush.is_none() {
            self.brush = unsafe { rt.CreateSolidColorBrush(&color as *const _, None).ok() };
        }
        let brush = self.brush.clone().ok_or("画刷创建失败")?;

        // 正方形按钮：边长 = 条高减上下留白；太窄时一起缩，别压扁
        let gap = (6.0 * scale).round().max(3.0);
        let mut btn = (h as f32 - 8.0 * scale).round().clamp(12.0, 44.0);
        if btn * 3.0 + gap * 2.0 > avail {
            btn = ((avail - gap * 2.0) / 3.0).floor().max(8.0);
        }
        let strip_w = btn * 3.0 + gap * 2.0;
        let x0 = match f.style.align {
            2 => right - strip_w,
            1 => left + (avail - strip_w) / 2.0,
            _ => left,
        };
        let top = ((h as f32 - btn) / 2.0).max(0.0);
        // 这一帧的几何写下来：命中判定 / 点击都读它
        if let Ok(mut g) = MEDIA_GEOM.lock() {
            *g = Some(MediaGeom { x0, top, btn, gap });
        }

        // 按钮过渡：每个键一个 0..2 的连续值（0 常态 / 1 悬停 / 2 按下）
        let now = Instant::now();
        let dt = self
            .media_at
            .map(|t| now.duration_since(t).as_secs_f32().clamp(0.004, 0.05))
            .unwrap_or(0.016);
        self.media_at = Some(now);
        if !self.media_on {
            self.media_on = true;
            self.btn_anim = [0.0; 3];
        }
        let hit = MEDIA_HIT.load(Ordering::Relaxed);
        let zone_hit = hit.div_euclid(10);
        let state = hit.rem_euclid(10);
        let k = 1.0 - (-dt / 0.040).exp();
        let mut busy = false;
        for i in 0..3 {
            let target = if hit >= 0 && zone_hit == i as i32 {
                if state >= 2 { 2.0 } else { 1.0 }
            } else {
                0.0
            };
            let d = target - self.btn_anim[i];
            if d.abs() > 0.004 {
                self.btn_anim[i] += d * k;
                busy = true;
            } else {
                self.btn_anim[i] = target;
            }
        }

        let playing = MEDIA_PLAYING.load(Ordering::Relaxed);
        // Segoe MDL2：E892 上一曲 / E768 播放 / E769 暂停 / E893 下一曲
        let items = ["\u{E892}", if playing { "\u{E769}" } else { "\u{E768}" }, "\u{E893}"];
        let r = (4.0 * scale).max(2.5);
        let icon_px = (btn * 0.46).clamp(9.0, 20.0);
        for (i, sym) in items.iter().enumerate() {
            let bx = x0 + (btn + gap) * i as f32;
            let v = self.btn_anim[i];
            // 三档之间连续插值：常态几乎透明，悬停薄白 + 亮边，按下底色压暗、亮边更明显
            let (fill, stroke, icon_a) = if v <= 1.0 {
                (0.018 + 0.075 * v, 0.045 * v, 1.0 - 0.10 * v)
            } else {
                let u = v - 1.0;
                (0.093 - 0.030 * u, 0.045 + 0.090 * u, 0.90 - 0.14 * u)
            };
            if fill > 0.003 {
                fill_round_color(
                    rt, &brush, bx, top, bx + btn, top + btn, r,
                    D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: fill },
                );
            }
            if stroke > 0.004 {
                stroke_round(
                    rt, &brush, bx, top, bx + btn, top + btn, r,
                    D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: stroke }, 1.0,
                );
            }
            let Some((lay, tw)) = self.symbol_layout(sym, h, icon_px) else {
                continue;
            };
            let cx = bx + btn / 2.0;
            unsafe {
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
        Ok(PaintOut { marquee: 0.0, animating: busy })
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
        let fit = self.fit_line(f, text, avail, row_h, base_px).ok_or("排版失败")?;
        let p = if f.style.anim == 2 { 1.0 } else { f.anim_p() };
        let animating = anim && p < 1.0 && !prev.trim().is_empty();
        let marquee = fit.marquee;

        if !animating {
            self.paint_line(rt, f, &fit, left, right, row_h, y_off, 0.0, alpha)?;
        } else if f.style.anim == 0 {
            // 淡入 = 依次淡出旧的、再淡入新的（不交叉叠字）
            let old_a = (1.0 - p / 0.5).clamp(0.0, 1.0);
            let new_a = ((p - 0.42) / 0.58).clamp(0.0, 1.0);
            if old_a > 0.01 {
                if let Some(old_fit) = self.fit_line(f, prev, avail, row_h, base_px) {
                    self.paint_line(rt, f, &old_fit, left, right, row_h, y_off, 0.0, alpha * old_a)?;
                }
            }
            if new_a > 0.01 {
                self.paint_line(rt, f, &fit, left, right, row_h, y_off, 0.0, alpha * new_a)?;
            }
        } else {
            // 滑动：新/旧各走各的位移，同时淡出淡入；裁到这一行的范围里，
            // 别让滑出去的字压到歌名 / 封面上
            let hf = row_h as f32;
            let wf = avail;
            let (ox_new, oy_new, ox_old, oy_old) = match f.style.anim_dir {
                1 => (0.0, -hf * (1.0 - p), 0.0, hf * p),  // 向下：新从上面来
                2 => (wf * (1.0 - p), 0.0, -wf * p, 0.0), // 向左：新从右边来
                3 => (-wf * (1.0 - p), 0.0, wf * p, 0.0), // 向右：新从左边来
                _ => (0.0, hf * (1.0 - p), 0.0, -hf * p), // 向上（默认）：新从下面来
            };
            let clip_top = y_off.max(0.0);
            let clip = D2D_RECT_F {
                left,
                top: clip_top,
                right,
                bottom: clip_top + hf,
            };
            unsafe {
                let _ = rt.PushAxisAlignedClip(&clip as *const _, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            if let Some(old_fit) = self.fit_line(f, prev, avail, row_h, base_px) {
                self.paint_line(
                    rt, f, &old_fit, left, right, row_h, y_off + oy_old, ox_old, alpha * (1.0 - p),
                )?;
            }
            self.paint_line(
                rt, f, &fit, left, right, row_h, y_off + oy_new, ox_new, alpha * p,
            )?;
            unsafe {
                let _ = rt.PopAxisAlignedClip();
            }
        }

        Ok(PaintOut { marquee, animating })
    }

    fn _unused_end_marker(&self) {}

}

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

#[link(name = "user32")]
extern "system" {
    fn GetAsyncKeyState(v_key: i32) -> i16;
}

/// 左键现在按着没有
fn left_down() -> bool {
    unsafe { (GetAsyncKeyState(0x01) as u16 & 0x8000) != 0 }
}

/// 右键现在按着没有
fn right_down() -> bool {
    unsafe { (GetAsyncKeyState(0x02) as u16 & 0x8000) != 0 }
}

/// 光标落在哪个按钮上（客户区物理像素）。
/// 按绘制时缓存的**精确按钮矩形**判：整条三等分对不上按钮之间的缝和上下留白，
/// 会"鼠标在按键上没反应 / 亮的是旁边的键"。
fn zone_at(x: f32, y: f32) -> Option<u32> {
    let g = match MEDIA_GEOM.lock() {
        Ok(g) => *g,
        Err(e) => *e.into_inner(),
    }?;
    zone_in(&g, x, y)
}

/// 纯函数版：给定几何，光标 (x, y) 落在哪个键上（不在任何键上 → None）
fn zone_in(g: &MediaGeom, x: f32, y: f32) -> Option<u32> {
    let ry = y - g.top;
    if ry < 0.0 || ry > g.btn {
        return None;
    }
    for i in 0..3u32 {
        let l = g.x0 + (g.btn + g.gap) * i as f32;
        if x >= l && x < l + g.btn {
            return Some(i);
        }
    }
    None
}

/// 每 16ms 轮询一次光标位置和左键状态，统一驱动：
/// 1) 停留够久 → 切到媒体控件；离开 → 恢复文字；
/// 2) 悬停 / 按下的高亮反馈；
/// 3) 点击（按下与抬起都在同一个键上才算）。
///
/// 不靠 WM_MOUSEMOVE / WM_LBUTTONDOWN：这个窗口默认是点击穿透的（WS_EX_TRANSPARENT），
/// 的命中测试只能靠 WS_EX_TRANSPARENT），光标下的消息经常收不到；而且以前
/// paint_once 每帧都 SetTimer(TIMER_HOVER)，动画期间 80ms 的到期时间被不断
/// 重置，轮询根本跑不到 —— 那就是"鼠标放上去没反应"。现在定时器只在状态
/// 切换时设一次，反馈完全由这里读全局光标算出来。
fn hover_tick(hwnd: HWND) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    // 只取判断要用的几个字段，不整体克隆 Frame
    let (visible, media_on, w, h) = {
        let g = match FRAME.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        match g.as_ref() {
            // 当前句没有歌词（前奏 / 间奏）也能出媒体控件：只要这一条在显示
            Some(f) => (f.visible, f.style.media, f.w, f.h),
            None => (false, false, 0, 0),
        }
    };
    if !visible {
        if CURSOR_OVER.swap(false, Ordering::Relaxed) {
            request_draw();
        }
        reset_hover(hwnd);
        return;
    }

    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    let mut cpt = pt;
    unsafe {
        let _ = ScreenToClient(hwnd, &mut cpt);
    }
    let inside = cpt.x >= 0 && cpt.x < w && cpt.y >= 0 && cpt.y < h;
    // 底色「仅悬停时显示」只看这一条有没有被光标压着，和媒体控件开没开无关
    if CURSOR_OVER.swap(inside, Ordering::Relaxed) != inside {
        request_draw();
    }

    if !media_on {
        reset_hover(hwnd);
        return;
    }

    if !inside {
        // 离开：已经弹出控件时给一小段宽限 —— 误滑出去马上回来仍保持控件，
        // 不用重新等停留延迟；超过宽限才真的收起来。
        if HOT_NOW.load(Ordering::Relaxed) {
            let now = Instant::now();
            let expired = {
                let mut g = match HOVER_LEAVE_AT.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                let at = *g.get_or_insert(now);
                now.duration_since(at).as_millis() as f32 >= HOT_GRACE_MS
            };
            if expired {
                reset_hover(hwnd);
            } else {
                // 光标不在控件上，别留着悬停 / 按下高亮
                set_media_hit(None, 0);
                if let Ok(mut st) = HOVER_STATE.lock() {
                    *st = Some(HoverState { press_zone: None, was_down: left_down() });
                }
            }
        } else {
            reset_hover(hwnd);
        }
        return;
    }
    // 在范围内：清掉离开时刻
    if let Ok(mut g) = HOVER_LEAVE_AT.lock() {
        *g = None;
    }

    // 进入窗口的停留计时
    let since = {
        let mut g = match HOVER_AT.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        *g.get_or_insert_with(Instant::now)
    };
    if !HOT_NOW.load(Ordering::Relaxed) {
        if since.elapsed().as_millis() as f32 >= HOT_DELAY_MS {
            set_hot(hwnd, true);
            // 控件要等下一帧画出来几何才更新，这一拍先不判命中。
            // was_down 记成当前状态：从外面按着左键拖进来不算"在按钮上按下"。
            if let Ok(mut st) = HOVER_STATE.lock() {
                *st = Some(HoverState { press_zone: None, was_down: left_down() });
            }
        }
        return;
    }

    let down = left_down();
    let zone = zone_at(cpt.x as f32, cpt.y as f32);
    let mut st = match HOVER_STATE.lock() {
        Ok(g) => *g,
        Err(e) => *e.into_inner(),
    }
    .unwrap_or_default();

    // 按下：记下落在哪个键上（落在空白处 → None，松开时不触发）
    if down && !st.was_down {
        st.press_zone = zone;
    }
    // 松开：抬起和按下在同一个键上才算一次点击
    let mut fire = None;
    if !down && st.was_down {
        if let (Some(pz), Some(cz)) = (st.press_zone, zone) {
            if pz == cz {
                fire = Some(cz);
            }
        }
        st.press_zone = None;
    }
    st.was_down = down;
    if let Ok(mut g) = HOVER_STATE.lock() {
        *g = Some(st);
    }

    // 按下态只在"按着的就是这个键"时显示；光标在任意键上都是悬停态
    let state = match zone {
        Some(z) if down && st.press_zone == Some(z) => 2,
        Some(_) => 1,
        None => 0,
    };
    set_media_hit(zone, state);

    if let Some(z) = fire {
        media_click(z);
        // 点完重新算停留，避免刚点完就缩回文字
        if let Ok(mut g) = HOVER_AT.lock() {
            *g = Some(Instant::now());
        }
    }
}

/// 清掉悬停 / 媒体控件相关的全部临时状态（隐藏、离开超时、没有歌词时）
fn reset_hover(hwnd: HWND) {
    let hot = HOT_NOW.load(Ordering::Relaxed);
    let has_state = HOVER_STATE.lock().map(|g| g.is_some()).unwrap_or(false);
    let had_timer = HOVER_AT.lock().map(|g| g.is_some()).unwrap_or(false);
    let had_leave = HOVER_LEAVE_AT.lock().map(|g| g.is_some()).unwrap_or(false);
    if !(hot || has_state || had_timer || had_leave) {
        return;
    }
    if let Ok(mut g) = HOVER_AT.lock() {
        *g = None;
    }
    if let Ok(mut g) = HOVER_LEAVE_AT.lock() {
        *g = None;
    }
    if let Ok(mut st) = HOVER_STATE.lock() {
        *st = None;
    }
    set_media_hit(None, 0);
    set_hot(hwnd, false);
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
        // 控件收起来了，悬停 / 按下的高亮和旧几何也别留着
        set_media_hit(None, 0);
        if let Ok(mut g) = MEDIA_GEOM.lock() {
            *g = None;
        }
    }
    // 控件显示期间不穿透：否则点在按钮上的左键会同时落到后面的任务栏
    // （如果这一条恰好压在图标上，就会顺带把程序点开）。窗口一直收不到鼠标
    // 消息也没关系 —— 反馈和点击都由 hover_tick 轮询算。
    //
    // 嵌入任务栏（跨进程子窗口）时**不要**动扩展样式：挂上父之后
    // SetWindowLongW(GWL_EXSTYLE) 会失败（错误 6），而且在 explorer 的输入线程处理
    // 鼠标时改样式可能把 explorer 带崩（右键媒体键崩溃的诱因之一）。
    // 嵌入模式下去留完全由 WM_NCHITTEST 决定。
    if !EMBED.load(Ordering::Relaxed) {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowLongW, SetWindowLongW, GWL_EXSTYLE,
            };
            let cur = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let bit = WS_EX_TRANSPARENT.0 as i32;
            let next = if hot { cur & !bit } else { cur | bit };
            if next != cur {
                let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, next);
            }
        }
    }
    request_draw();
}

/// 光标悬停 / 按下的是第几个键：值 = 序号 + 状态×10（0 无 / 1 悬停 / 2 按下），-1 = 没有
/// 媒体键命中状态编码：序号×10 + 状态（-1 = 没有）。
///
/// draw_media 里按 div_euclid(10) 取序号、rem_euclid(10) 取状态。
/// 以前写成"序号 + 状态×10"，除了中间的键（zone=1,state=1 → 11）以外全解错，
/// 表现就是"只有暂停键有反馈，前后两键没反应/亮错键"。
fn encode_hit(zone: Option<u32>, state: i32) -> i32 {
    match zone {
        Some(z) => z as i32 * 10 + state,
        None => -1,
    }
}

fn set_media_hit(zone: Option<u32>, state: i32) {
    let v = encode_hit(zone, state);
    if MEDIA_HIT.swap(v, Ordering::Relaxed) != v {
        request_draw();
    }
}

/// 点媒体控件。调用的是 player 里那几个命令后面的实现，异步的丢进运行时里跑。
fn media_click(zone: u32) {
    if !HOT_NOW.load(Ordering::Relaxed) {
        return;
    }
    match zone {
        0 => {
            tauri::async_runtime::spawn(async {
                let _ = crate::player::media_prev().await;
            });
        }
        1 => {
            let playing = MEDIA_PLAYING.load(Ordering::Relaxed);
            // 先把图标切过去，别等播放器回报（SMTC 有时几百毫秒才更新）
            MEDIA_PLAYING.store(!playing, Ordering::Relaxed);
            request_draw();
            tauri::async_runtime::spawn(async move {
                let _ = crate::player::media_set(!playing).await;
            });
        }
        _ => {
            tauri::async_runtime::spawn(async {
                let _ = crate::player::media_next().await;
            });
        }
    }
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
        // 跨进程子窗口最关键的保险：explorer 右键任务栏 / 做 UIA 遍历时会向所有子窗口
        // 同步发 WM_GETOBJECT 并等回应。我们直接回 0 让它跳过这个子窗口，
        // 否则 explorer 等超时会被判无响应并重启（上一版"右键任务栏 explorer 崩溃"）。
        WM_GETOBJECT => LRESULT(0),
        // 点媒体键也别抢焦点
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // 内容全部由 UpdateLayeredWindow 提交，不需要系统擦背景 / 走 WM_PAINT 绘制
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        // 默认整窗穿透，只在悬停出媒体控件时对媒体键放行，免得点到后面的任务栏。
        // 悬停 / 点击判定不靠鼠标消息（由 hover_tick 轮询算），这里只决定去留。
        WM_NCHITTEST => {
            // 右键一律让给后面的任务栏：explorer 右键自己的任务栏是正常路径，
            // 要是按到我们的子窗口上再转发上下文菜单，很容易把 explorer 带崩。
            if right_down() {
                LRESULT(HTTRANSPARENT as isize)
            } else if HOT_NOW.load(Ordering::Relaxed) {
                // 只有真的在媒体键上才接点击；别的地方继续让给任务栏
                let mut pt = POINT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                }
                let mut cpt = pt;
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut cpt);
                }
                if zone_at(cpt.x as f32, cpt.y as f32).is_some() {
                    LRESULT(HTCLIENT as isize)
                } else {
                    LRESULT(HTTRANSPARENT as isize)
                }
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        // 鼠标按键消息全部就地吃掉，绝不交给 DefWindowProc 往父窗口（任务栏）转发：
        // 子窗口的 WM_RBUTTONUP / WM_CONTEXTMENU 一旦冒到 Shell_TrayWnd，
        // explorer 处理来自外部子窗口的菜单消息会崩（媒体键上右键崩溃的根因）。
        // 悬停 / 点击本来就不靠这些消息（hover_tick 轮询 GetAsyncKeyState）。
        WM_RBUTTONDOWN => {
            if HOT_NOW.load(Ordering::Relaxed) {
                set_hot(hwnd, false);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP
        | WM_RBUTTONDBLCLK
        | WM_CONTEXTMENU
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_LBUTTONDBLCLK
        | WM_MBUTTONDOWN
        | WM_MBUTTONUP
        | WM_MBUTTONDBLCLK => LRESULT(0),
        // 控件可点时别显示系统默认的"繁忙"光标：按键上给手型，其余地方给普通箭头
        WM_SETCURSOR => {
            if HOT_NOW.load(Ordering::Relaxed) {
                let mut pt = POINT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                }
                let mut cpt = pt;
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut cpt);
                }
                let on_key = zone_at(cpt.x as f32, cpt.y as f32).is_some();
                unsafe {
                    if let Ok(c) = LoadCursorW(None, if on_key { IDC_HAND } else { IDC_ARROW }) {
                        let _ = SetCursor(c);
                    }
                }
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        // owner（任务栏）被销毁时 owned 窗口会跟着销毁 —— explorer 重启就是这条路。
        // 记下来让守护线程重建，不能留着失效的句柄。
        WM_DESTROY => {
            HWND_RAW.store(0, Ordering::SeqCst);
            TASKBAR_RAW.store(0, Ordering::SeqCst);
            EMBED.store(false, Ordering::SeqCst);
            HOVER_TIMER_ON.store(false, Ordering::Relaxed);
            ANIM_TIMER_ON.store(false, Ordering::Relaxed);
            HOT_NOW.store(false, Ordering::Relaxed);
            CURSOR_OVER.store(false, Ordering::Relaxed);
            if let Ok(mut g) = HOVER_LEAVE_AT.lock() {
                *g = None;
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m == created && created != 0 => {
            attach_window(hwnd);
            paint_once(hwnd);
            LRESULT(0)
        }
        WM_TRAY_REDRAW => {
            paint_once(hwnd);
            LRESULT(0)
        }
        WM_RAISE => {
            // 嵌入子窗口的 z-order 跟着任务栏走，不需要也不该再置顶
            if !EMBED.load(Ordering::Relaxed) {
                raise_above_taskbar(hwnd);
            }
            LRESULT(0)
        }
        WM_ATTACH => {
            attach_window(hwnd);
            paint_once(hwnd);
            LRESULT(0)
        }
        WM_TOP_Z => {
            ensure_top(hwnd);
            LRESULT(0)
        }
        WM_CLOSE_WINDOW => {
            // 先解父、恢复顶层样式再销毁：别让 explorer 替我们收尾，
            // 也避免子窗口在销毁过程中被任务栏访问到
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
                if EMBED.swap(false, Ordering::SeqCst) {
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
                    let top = (style & !WS_CHILD.0) | WS_POPUP.0;
                    SetWindowLongPtrW(hwnd, GWL_STYLE, top as isize);
                    let _ = SetParent(hwnd, HWND::default());
                }
                let _ = DestroyWindow(hwnd);
            }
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

/// 当前这一条所在显示器对应的任务栏窗口：主任务栏 `Shell_TrayWnd`，
/// 副屏任务栏 `Shell_SecondaryTrayWnd`；同屏有多个时取第一个，读不到返回 None。
fn taskbar_for_point(x: i32, y: i32) -> Option<HWND> {
    unsafe {
        let mut list: Vec<HWND> = Vec::new();
        if let Ok(t) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !t.0.is_null() {
                list.push(t);
            }
        }
        let mut after = HWND::default();
        loop {
            match FindWindowExW(HWND::default(), after, w!("Shell_SecondaryTrayWnd"), None) {
                Ok(h) if !h.0.is_null() => {
                    list.push(h);
                    after = h;
                }
                _ => break,
            }
        }
        if list.is_empty() {
            return None;
        }
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        list.iter()
            .copied()
            .find(|&h| MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) == mon)
            .or_else(|| list.first().copied())
    }
}

/// Frame 当前所在位置对应的任务栏
fn current_taskbar() -> Option<HWND> {
    let (x, y) = {
        let g = match FRAME.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.as_ref().map(|f| (f.x, f.y)).unwrap_or((0, 0))
    };
    taskbar_for_point(x, y)
}

/// 测试逃生口：`LYRICSFLOAT_TRAY_MODE=topmost` 强制走旧的 owned 顶层方案
fn force_toplevel() -> bool {
    static FORCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCE.get_or_init(|| {
        matches!(
            std::env::var("LYRICSFLOAT_TRAY_MODE").as_deref(),
            Ok("topmost")
        )
    })
}

/// 尝试把窗口挂成任务栏的跨进程子窗口（`WS_CHILD` + 分层）。
///
/// 顺序有讲究（实测）：
/// 1. `WS_EX_LAYERED | WS_EX_NOPARENTNOTIFY` 在 `CreateWindowExW` 里就给好 ——
///    挂上任务栏之后对跨进程子窗口调 `SetWindowLongPtrW(GWL_EXSTYLE)` 会失败（错误 6）；
/// 2. 先切 `WS_CHILD` 再 `SetParent`；
/// 3. 回验 `GetParent` 确实是那根任务栏，失败恢复顶层样式返回 false 让调用方降级；
/// 4. 改了样式再 `SWP_FRAMECHANGED` 让系统按子窗口重新算一遍。
fn embed_child(hwnd: HWND, tb: HWND) -> bool {
    unsafe {
        if !IsWindow(tb).as_bool() {
            return false;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let child = (style & !WS_POPUP.0) | WS_CHILD.0;
        SetWindowLongPtrW(hwnd, GWL_STYLE, child as isize);
        let _ = SetParent(hwnd, tb);
        let parent = GetParent(hwnd).unwrap_or_default();
        if parent != tb || !IsWindow(tb).as_bool() {
            let cur = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let top = (cur & !WS_CHILD.0) | WS_POPUP.0;
            SetWindowLongPtrW(hwnd, GWL_STYLE, top as isize);
            let _ = SetParent(hwnd, HWND::default());
            return false;
        }
        // 注意：这里**不要**再用 SetWindowLongPtrW 改 GWL_EXSTYLE ——
        // 跨进程子窗口挂上父窗口之后改扩展样式会直接失败（ERROR_INVALID_HANDLE 6），
        // 所以 WS_EX_LAYERED / WS_EX_NOPARENTNOTIFY 必须在 CreateWindowExW 里就给好。
        // 必须 HWND_TOP（不能 SWP_NOZORDER）：任务栏的子窗口里排在最上面的是
        // Windows.UI.Composition.DesktopWindowContentBridge（整条任务栏的绘制内容），
        // SetParent 进来的新子窗口默认排在它下面 —— 位置全对但会被任务栏盖住、
        // 看起来就是"歌词/控件没画出来"（explorer 重启后尤其明显）。
        let _ = SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        true
    }
}

/// 保证自己排在任务栏所有子窗口的最上面。
///
/// 任务栏的 XAML 内容桥（`Windows.UI.Composition.DesktopWindowContentBridge`）在
/// explorer 刚重启 / 任务栏初始化时会把自己抬到兄弟窗口顶端，把我们的歌词压到下面 ——
/// 位置和提交都正常，但整条被任务栏内容盖住（"重启后不绘制"）。
/// 已经有兄弟排到前面（`GW_HWNDPREV` 非空）时才调 `SetWindowPos`，已经在最上面就什么都不做。
fn ensure_top(hwnd: HWND) {
    if !EMBED.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        let prev = GetWindow(hwnd, GW_HWNDPREV).unwrap_or_default();
        if !prev.0.is_null() {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

/// 守护线程每隔一会儿调一次：让窗口线程检查并重新置顶（PostMessage，不跨线程动窗口）
pub fn keep_on_top() {
    if !EMBED.load(Ordering::Relaxed) {
        return;
    }
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(HWND(raw as _), WM_TOP_Z, WPARAM(0), LPARAM(0));
    }
}

/// 降级方案：owner 设成任务栏的顶层分层窗口 + `HWND_TOPMOST`。
///
/// 只在 `SetParent` 失败 / 环境变量强制时走这里；z-order 靠 foreground 事件补置顶。
fn attach_fallback(hwnd: HWND, tb: HWND) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let top = (style & !WS_CHILD.0) | WS_POPUP.0;
        if top != style {
            SetWindowLongPtrW(hwnd, GWL_STYLE, top as isize);
            let _ = SetParent(hwnd, HWND::default());
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_LAYERED.0 == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as isize);
        }
        // 顶层窗口的 GWLP_HWNDPARENT 就是 owner
        if GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT) != tb.0 as isize {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, tb.0 as isize);
        }
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    raise_above_taskbar(hwnd);
}

/// 挂载/重挂入口（只在窗口线程调用）：首次优先嵌入任务栏，失败才降级顶层。
fn attach_window(hwnd: HWND) {
    let Some(tb) = current_taskbar() else {
        crate::logbuf::warn("任务栏歌词：没找到任务栏窗口，等 TaskbarCreated 再挂");
        return;
    };
    if EMBED.load(Ordering::Relaxed) {
        // 已经嵌着：父窗口还是这根任务栏就不用动
        let parent = unsafe { GetParent(hwnd).unwrap_or_default() };
        if parent == tb {
            TASKBAR_RAW.store(tb.0 as isize, Ordering::SeqCst);
            return;
        }
        if embed_child(hwnd, tb) {
            TASKBAR_RAW.store(tb.0 as isize, Ordering::SeqCst);
            reset_shown();
            crate::logbuf::info(&format!(
                "任务栏歌词：重新嵌入任务栏（子窗口）hwnd={:?} taskbar={:?}",
                hwnd.0, tb.0
            ));
            return;
        }
        EMBED.store(false, Ordering::SeqCst);
        attach_fallback(hwnd, tb);
        TASKBAR_RAW.store(tb.0 as isize, Ordering::SeqCst);
        crate::logbuf::warn("任务栏歌词：重新嵌入失败，降级为 owned 顶层窗口");
        return;
    }
    // 首次挂载才尝试嵌入；已经是降级模式的窗口不再反复试，免得来回切
    if TASKBAR_RAW.load(Ordering::SeqCst) == 0 && !force_toplevel() && embed_child(hwnd, tb) {
        EMBED.store(true, Ordering::SeqCst);
        TASKBAR_RAW.store(tb.0 as isize, Ordering::SeqCst);
        reset_shown();
        crate::logbuf::info(&format!(
            "任务栏歌词：已嵌入任务栏（子窗口）hwnd={:?} taskbar={:?}",
            hwnd.0, tb.0
        ));
        return;
    }
    if !force_toplevel() {
        crate::logbuf::warn("任务栏歌词：嵌入任务栏失败，降级为 owned 顶层窗口");
    }
    EMBED.store(false, Ordering::SeqCst);
    attach_fallback(hwnd, tb);
    TASKBAR_RAW.store(tb.0 as isize, Ordering::SeqCst);
    crate::logbuf::info(&format!(
        "任务栏歌词：已挂到任务栏上方（owned 顶层窗口）hwnd={:?} taskbar={:?}",
        hwnd.0, tb.0
    ));
}

/// 放进 topmost 带并重排在最前（不动位置/尺寸/焦点）。
fn raise_above_taskbar(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
        );
    }
}

/// 前景切到任务栏时补一次置顶（事件驱动，不轮询）。
unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _idobject: i32,
    _idchild: i32,
    _thread: u32,
    _time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND {
        return;
    }
    // 嵌入子窗口的 z-order 已经跟着任务栏走，不需要再抬
    if EMBED.load(Ordering::Relaxed) {
        return;
    }
    // 只认任务栏自己；开始菜单 / 通知中心 / 普通窗口成为前景时不动，免得盖住它们
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return;
    }
    let cls = String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]);
    if cls != "Shell_TrayWnd" && cls != "Shell_SecondaryTrayWnd" {
        return;
    }
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(HWND(raw as _), WM_RAISE, WPARAM(0), LPARAM(0));
        }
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
            // 必须给个默认光标：没注册 hCursor 时系统在可点击态会显示"繁忙"那种等待光标
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        // 模式每次新建窗口都重新判定；EMBED 在 attach_window 里决定
        EMBED.store(false, Ordering::SeqCst);
        TASKBAR_RAW.store(0, Ordering::SeqCst);

        let Ok(hwnd) = CreateWindowExW(
            // 分层 + NOPARENTNOTIFY 必须建窗时就带上（跨进程子窗口挂上父之后改不了扩展样式）
            WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW
                | WS_EX_NOPARENTNOTIFY,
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
        // 前景切到任务栏时把它抬回最前：只注册一次，消息循环里统一处理
        // （HWINEVENTHOOK 是裸指针，不能直接放 OnceLock，用原子量存句柄地址）
        static HOOK_RAW: AtomicIsize = AtomicIsize::new(0);
        if HOOK_RAW.load(Ordering::Relaxed) == 0 {
            let h = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            HOOK_RAW.store(h.0 as isize, Ordering::Relaxed);
        }
        RENDERER.with(|r| {
            match Renderer::new() {
                Ok(rd) => *r.borrow_mut() = Some(rd),
                Err(e) => crate::logbuf::error(&format!("任务栏歌词：Direct2D 初始化失败（{e}）")),
            }
        });
        attach_window(hwnd);
        crate::logbuf::info("任务栏歌词：原生窗口线程已启动（嵌入任务栏子窗口 / 失败降级顶层 + Direct2D）");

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

/// 挂载/重挂成功后让下一次绘制重新走一遍 ShowWindow（可见窗口换父之后要重新显示）
fn reset_shown() {
    RENDERER.with(|r| {
        if let Ok(mut b) = r.try_borrow_mut() {
            if let Some(rd) = b.as_mut() {
                rd.shown = false;
            }
        }
    });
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
        if HOVER_TIMER_ON.swap(false, Ordering::AcqRel) {
            unsafe {
                let _ = KillTimer(hwnd, TIMER_HOVER);
            }
        }
        if ANIM_TIMER_ON.swap(false, Ordering::AcqRel) {
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ANIM);
            }
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        return;
    }

    // 悬停 / 按键轮询：只在这里从 false→true 时挂一次。
    // 以前每帧都调 SetTimer，到期时间被不断重置 —— 动画期间轮询永远跑不到，
    // 表现就是"鼠标放到媒体按键上没反应"。
    if !HOVER_TIMER_ON.swap(true, Ordering::AcqRel) {
        unsafe {
            SetTimer(hwnd, TIMER_HOVER, HOVER_TICK_MS, None);
        }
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

    // 动画定时器同理：只在 false→true / true→false 时调 SetTimer / KillTimer
    if busy {
        if !ANIM_TIMER_ON.swap(true, Ordering::AcqRel) {
            unsafe {
                SetTimer(hwnd, TIMER_ANIM, FRAME_MS, None);
            }
        }
    } else if ANIM_TIMER_ON.swap(false, Ordering::AcqRel) {
        unsafe {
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
#[allow(dead_code)]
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

/// 设几何（屏幕坐标 + 物理像素尺寸）与可见性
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
/// 任务栏连同我们的 owned 窗口一起被销毁，而 `WM_DESTROY` 是发给窗口线程的 —— 那几拍
/// 里句柄还留在原子量上，`alive()` 照样返回 true，守护线程就一直往一个死窗口上画，
/// 用户看到的就是"改了图标对齐，任务栏歌词没了"。多问一句 `IsWindow` 最省事。
pub fn alive() -> bool {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(HWND(raw as _)).as_bool() }
}

/// 还挂在对的任务栏上吗？
///
/// - 嵌入模式：`GetParent(hwnd)` 必须是当前那根任务栏的句柄；
/// - 降级顶层模式：owner（`GW_OWNER`）必须是当前那根任务栏。
///
/// explorer 重启 / 任务栏重建 / 改对齐方式后 `Shell_TrayWnd` 会换句柄，这里返回 false，
/// 守护线程会发 `WM_ATTACH` 重新挂；窗口没了（`!alive()`）则重建。
pub fn attached() -> bool {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as _);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        let Some(tb) = current_taskbar() else {
            return false;
        };
        if EMBED.load(Ordering::Relaxed) {
            GetParent(hwnd).unwrap_or_default() == tb
        } else {
            GetWindow(hwnd, GW_OWNER).unwrap_or_default() == tb
        }
    }
}

/// 重新挂到（新的）任务栏上。窗口操作统一交给窗口线程（消息 WM_ATTACH），
/// 不在这里跨线程改样式/父窗口。
pub fn reattach() {
    let raw = HWND_RAW.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(HWND(raw as _), WM_ATTACH, WPARAM(0), LPARAM(0));
    }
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
        // 交给窗口线程拆（先解父、恢复顶层样式再销毁），跨线程不直接动子窗口
        let _ = PostMessageW(HWND(raw as _), WM_CLOSE_WINDOW, WPARAM(0), LPARAM(0));
        HOVER_TIMER_ON.store(false, Ordering::Relaxed);
        ANIM_TIMER_ON.store(false, Ordering::Relaxed);
    }
    // 等线程真的退出（它退出时才把 SPAWNED 置回 false），最多等 400ms ——
    // 否则紧接着重新开启会看到 SPAWNED 还是 true、窗口却没建出来
    for _ in 0..40 {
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

    /// 「有字」的像素数：看预乘后的红通道亮度。
    ///
    /// 不能只看 alpha：现在整条有一层深色底板（alpha≈224），那会把每个像素都算进来。
    /// 底板的 RGB 只有 ~20，白字 / 橙色封面在预乘后红通道都明显更高。
    fn lit(px: &[u8], i: usize) -> bool {
        px[i * 4] > 70
    }

    /// 有字的像素数：用来确认"确实画出字了"，而不是一片空
    fn ink(ptr: *const u8, w: i32, h: i32) -> usize {
        let n = (w * h) as usize;
        let px = unsafe { std::slice::from_raw_parts(ptr, n * 4) };
        (0..n).filter(|i| lit(px, *i)).count()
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
                if lit(px, (y * w + x) as usize) {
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
                    // 看预乘后的亮度：动画中段新句子不透明度只有一半，但依然比底板亮
                    if px[i] > 70 {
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
                if lit(px, (y * w + x) as usize) {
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
                if px[((y * w + x) * 4) as usize] > 70 {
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

        // 命中判定：必须按精确按钮矩形来（中心命中自己、缝和上下留白不命中）
        let g = MediaGeom { x0: 20.0, top: 4.0, btn: 32.0, gap: 4.0 };
        for i in 0..3u32 {
            let cx = g.x0 + (g.btn + g.gap) * i as f32 + g.btn / 2.0;
            assert_eq!(zone_in(&g, cx, g.top + g.btn / 2.0), Some(i));
        }
        assert_eq!(zone_in(&g, g.x0 - 2.0, g.top + g.btn / 2.0), None);
        assert_eq!(zone_in(&g, g.x0 + g.btn + g.gap / 2.0, g.top + 8.0), None, "按钮之间的缝不该命中");
        assert_eq!(zone_in(&g, g.x0 + 8.0, g.top - 2.0), None, "按钮上方不该命中");
        assert_eq!(zone_in(&g, g.x0 + 8.0, g.top + g.btn + 2.0), None, "按钮下方不该命中");

        // 第一帧画出控件，几何被记下来
        r.render(&f, w, h).expect("渲染");
        let real = MEDIA_GEOM.lock().unwrap().expect("控件几何没记下来");
        assert!(real.btn > 10.0 && real.btn <= 44.0);

        // 悬停中间那个键，等过渡收敛
        set_media_hit(Some(1), 1);
        for _ in 0..200 {
            let out = r.render(&f, w, h).expect("渲染");
            if !out.animating {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        assert!(ink(r.dib_ptr, w, h) > 100, "控件没画出来");
        let _ = save_bmp("target/tray-test-media.bmp", r.dib_ptr, w, h);
        set_media_hit(None, 0);
        MEDIA_GEOM.lock().unwrap().take();
    }

    /// 当前句没有歌词（前奏 / 间奏）时，悬停也要能出媒体控件，不能只在有歌词时才换
    #[test]
    fn media_strip_shows_without_lyric_line() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let mut f = mk_frame("", 0, 2, false);
        f.title = "歌名".into();
        f.artist = "歌手".into();
        f.style.media = true;
        f.hot = true;
        f.anim_at = None;
        let (w, h) = (420, 40);
        r.render(&f, w, h).expect("渲染");
        let real = MEDIA_GEOM.lock().unwrap().expect("无歌词悬停时没画出媒体控件");
        assert!(real.btn > 10.0 && real.btn <= 44.0);
        assert!(ink(r.dib_ptr, w, h) > 100, "控件没画出来");
        MEDIA_GEOM.lock().unwrap().take();
    }

    /// 双行滑动切换：两行作为一整块一起平移（上下半屏分别是旧块 / 新块），
    /// 不再各自只在自己的半行里滑导致两层字叠在一起。
    #[test]
    fn double_slide_moves_as_one_block() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let (w, h) = (420, 40);
        let mut f = mk_frame("新第一行", 0, 2, false);
        f.w = w;
        f.h = h;
        f.style.lines = 2;
        f.style.anim = 1;
        f.style.anim_dir = 0; // 向上
        f.second = "新第二行".into();
        f.prev = "旧第一行".into();
        f.prev_second = "旧第二行".into();
        // 中段 p≈0.5：旧块整块上移半条（旧第二行落在上半屏）
        //           新块整块从下方进半条（新第一行落在下半屏）
        f.anim_at = Some(Instant::now() - std::time::Duration::from_millis((ANIM_MS * 0.5) as u64));
        r.render(&f, w, h).expect("渲染");
        let top = ink_rows(r.dib_ptr, w, 0, h / 2);
        let bottom = ink_rows(r.dib_ptr, w, h / 2, h);
        let _ = save_bmp("target/tray-test-double-slide.bmp", r.dib_ptr, w, h);
        assert!(top > 20, "上半屏应该有旧块（墨迹 {top}）");
        assert!(bottom > 20, "下半屏应该有新块（墨迹 {bottom}）");
    }

    /// 三个键的悬停 / 按下状态都必须能编码再解出来（原来只有中间的键对得上）
    #[test]
    fn media_hit_code_round_trips_for_all_keys() {
        for z in 0..3u32 {
            for st in 1..=2i32 {
                let v = encode_hit(Some(z), st);
                assert_eq!(v.div_euclid(10), z as i32, "zone 解错（z={z}, st={st}）");
                assert_eq!(v.rem_euclid(10), st, "state 解错（z={z}, st={st}）");
            }
        }
        assert_eq!(encode_hit(None, 0), -1);
    }

    /// 关闭底色后，整条应该是透明的（角落 alpha=0），字照样画
    /// 底色「仅悬停时显示」与不透明度：开关判定和透明度取值
    #[test]
    fn backdrop_hover_and_opacity_rules() {
        let mut st = Style::default();
        assert!(!st.backdrop, "底色默认关闭");
        st.backdrop = true;
        // 打开后：常显、0.88
        assert_eq!(backdrop_alpha(&st, false), Some(0.88));
        st.backdrop_hover = true;
        assert_eq!(backdrop_alpha(&st, false), None, "仅悬停时，光标不在上面不该画底色");
        assert_eq!(backdrop_alpha(&st, true), Some(0.88));
        st.backdrop_opacity = 0.35;
        assert_eq!(backdrop_alpha(&st, true), Some(0.35));
        st.backdrop = false;
        assert_eq!(backdrop_alpha(&st, true), None, "关掉底色后悬停也不画");
    }

    #[test]
    fn backdrop_can_be_turned_off() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let mut f = mk_frame("没有底色的歌词", 0, 2, false);
        f.style.backdrop = false;
        f.anim_at = None;
        let (w, h) = (420, 32);
        r.render(&f, w, h).expect("渲染");
        let px = unsafe { std::slice::from_raw_parts(r.dib_ptr, (w * h) as usize * 4) };
        let corner = px[3];
        assert_eq!(corner, 0, "关掉底色后角落应该完全透明，实测 alpha={corner}");
        assert!(ink(r.dib_ptr, w, h) > 100, "关掉底色后字没画出来");
    }

    /// 底色颜色可自选：设成红色后，底板区域应该偏红
    #[test]
    fn backdrop_uses_custom_color() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let mut f = mk_frame("红色底板", 0, 2, false);
        f.style.backdrop = true;
        f.style.backdrop_color = 0xFFFF_0000;
        f.anim_at = None;
        let (w, h) = (420, 32);
        r.render(&f, w, h).expect("渲染");
        let px = unsafe { std::slice::from_raw_parts(r.dib_ptr, (w * h) as usize * 4) };
        // 右侧空白处（避开文字）看预乘后的颜色：B,G 应该都很低，R 高（预乘 0.88）
        let i = ((h as usize / 2) * w as usize + (w as usize - 20)) * 4;
        // DIB 是 BGRA：R 在 +2，B 在 +0
        assert!(px[i + 2] > 180 && px[i + 1] < 40 && px[i] < 40, "底板不是自定义的红色：{:?}", &px[i..i + 4]);
    }

    /// 双行向上滚动：旧第二行 == 新第一行时只滚一格（旧第一行滚出、新第一行升上来、
    /// 新第二行从下面进来）。中段应是：上半屏新第一行，下半屏新第二行，旧第一行大半已出界。
    #[test]
    fn double_slide_rolls_one_line() {
        let mut r = Renderer::new().expect("Direct2D 初始化");
        warm(&mut r);
        let (w, h) = (420, 40);
        let mut f = mk_frame("第二句歌词", 0, 2, false);
        f.w = w;
        f.h = h;
        f.style.lines = 2;
        f.style.anim = 1;
        f.style.anim_dir = 0;
        f.second = "第三句歌词".into();
        f.prev = "第一句歌词".into();
        f.prev_second = "第二句歌词".into(); // 旧第二行就是新第一行
        f.anim_at = Some(Instant::now() - std::time::Duration::from_millis((ANIM_MS * 0.5) as u64));
        r.render(&f, w, h).expect("渲染");
        let top = ink_rows(r.dib_ptr, w, 0, h / 2);
        let bottom = ink_rows(r.dib_ptr, w, h / 2, h);
        let _ = save_bmp("target/tray-test-double-roll.bmp", r.dib_ptr, w, h);
        assert!(top > 20, "上半屏应该有正在升上来的新第一行（墨迹 {top}）");
        assert!(bottom > 20, "下半屏应该有从下面进来的新第二行（墨迹 {bottom}）");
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
