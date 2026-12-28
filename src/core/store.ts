import { reactive } from 'vue'
import type { LyricDoc } from './types'
import type { VizFrame } from './bridge'

/** 自定义在线词源的一条请求头 */
export interface CustomHeader {
  name: string
  value: string
}

/**
 * 自定义在线词源的配置（实验性）。
 * 只发 http/https GET，不执行脚本；路径语法只有 `a.b[0].c`。
 */
export interface CustomSourceConfig {
  /** 搜索 URL 模板，占位符 {q} {artist} {duration} */
  searchUrl: string
  /** 搜索与取歌词都会带上的请求头（Cookie 会被丢弃） */
  searchHeaders: CustomHeader[]
  /** 候选数组的 JSON 路径，空 = 顶层数组 */
  listPath: string
  idPath: string
  titlePath: string
  artistPath: string
  durationPath: string
  /** 候选时长的单位：ms 或 s */
  durationUnit: 'ms' | 's'
  /** 歌词 URL 模板，占位符 {id} */
  lyricUrl: string
  /** 歌词文本的 JSON 路径，空 = 整个响应体就是歌词 */
  lyricPath: string
  lyricEncoding: 'utf-8' | 'gbk'
  /** 取到的歌词文本是否先做 Base64 解码 */
  lyricDecode: 'none' | 'base64'
  /** 是否反转义 \n \uXXXX / HTML 实体 */
  unescape: boolean
}

/** 网易云增强（BetterNCM 数据桥）的安装与启用状态，跟设置一起导入导出 */
export interface NcmEnhanceSettings {
  enabled: boolean
  installed: boolean
  /** BetterNCM 的 plugins 目录 */
  pluginDir: string
  /** 已安装的插件目录（plugins/lyricsfloat-enhance） */
  pluginPath: string
  pluginVersion: string
  ncmVersion: string
  bnVersion: string
}

/** 一个词源。内置三源 + 用户导入的本地文件夹 + 自定义在线源 */
export interface LyricSource {
  /** 内置源：netease / lrclib / lrccx；本地源：local:<时间戳>；自定义源：custom:<时间戳> */
  id: string
  kind: 'builtin' | 'local' | 'custom'
  /** 界面显示名。本地源用文件夹名 */
  name: string
  /** 仅本地源：文件夹绝对路径 */
  path?: string
  /** 仅自定义源：URL 模板与 JSON 路径配置 */
  custom?: CustomSourceConfig
  enabled: boolean
}

/** 校验并收敛一份自定义源配置；地址不合法就返回 null（这条词源直接丢弃）。导入/保存共用 */
export function tameCustom(raw: unknown): CustomSourceConfig | null {
  if (!raw || typeof raw !== 'object') return null
  const c = raw as Record<string, unknown>
  const str = (v: unknown, max = 2000): string => (typeof v === 'string' ? v.trim().slice(0, max) : '')
  const searchUrl = str(c.searchUrl)
  const lyricUrl = str(c.lyricUrl)
  if (!/^https?:\/\//i.test(searchUrl) || !/^https?:\/\//i.test(lyricUrl)) return null
  const headers: CustomHeader[] = []
  if (Array.isArray(c.searchHeaders)) {
    for (const h of c.searchHeaders) {
      if (!h || typeof h !== 'object') continue
      const name = str((h as Record<string, unknown>).name, 80).replace(/[\r\n]/g, '')
      const value = str((h as Record<string, unknown>).value, 1000).replace(/[\r\n]/g, '')
      if (!name || /^cookie$/i.test(name)) continue
      if (headers.some((x) => x.name.toLowerCase() === name.toLowerCase())) continue
      if (headers.length >= 16) break
      headers.push({ name, value })
    }
  }
  const path = (v: unknown): string => str(v, 200)
  return {
    searchUrl,
    searchHeaders: headers,
    listPath: path(c.listPath),
    idPath: path(c.idPath),
    titlePath: path(c.titlePath),
    artistPath: path(c.artistPath),
    durationPath: path(c.durationPath),
    durationUnit: c.durationUnit === 's' ? 's' : 'ms',
    lyricUrl,
    lyricPath: path(c.lyricPath),
    lyricEncoding: c.lyricEncoding === 'gbk' ? 'gbk' : 'utf-8',
    lyricDecode: c.lyricDecode === 'base64' ? 'base64' : 'none',
    unescape: c.unescape === true,
  }
}

/** 内置词源，顺序即默认优先级。内置源不可删除 */
export const BUILTIN_SOURCES: LyricSource[] = [
  { id: 'netease', kind: 'builtin', name: '网易云', enabled: true },
  { id: 'lrclib', kind: 'builtin', name: 'LRCLIB', enabled: true },
  { id: 'lrccx', kind: 'builtin', name: 'lrc.cx', enabled: true },
]

export interface AppSettings {
  /**
   * 歌词面板总开关。关掉时窗口整个收起来，词板相关的所有设置都不再生效，
   * 设置页里也只剩这一个开关（其余项收起、其它二级页签禁用）。
   */
  board: {
    on: boolean
  }
  window: {
    width: number
    height: number
  }
  appearance: {
    fontFamily: string
    fontSize: number
    fontWeight: number
    currentScale: number
    lineHeight: number
    blurStep: number
    blurMax: number
    fadeStep: number
    /** 水平对齐：只影响文本在行内的位置 */
    align: 'left' | 'center' | 'right'
    /** 垂直对齐：当前句贴顶，还是压在窗口正中 */
    vAlign: 'top' | 'center'
    /** 某句太长超出词板宽度时，自动把这一句缩到放得下 */
    autoFit: boolean
    /**
     * 换行：某句太长时折成多行，而不是缩小。
     * 与 autoFit 互斥（设置页里是一对二选一），同开时以 autoWrap 为准。
     */
    autoWrap: boolean
    shadow: number
    shadowColor: string
    /** 描边宽度（px），0 = 不描边 */
    strokeWidth: number
    strokeColor: string
    colorCurrent: string
    colorOther: string
    colorHighlight: string
    /**
     * 字色来源：单色（分别取三个色值）/ 从封面取色。
     *
     * 封面色直接当字色很容易和玻璃背景糊成一片，所以取到之后会按背景亮度
     * 往黑或白推一档（见 core/theme.ts），描边也跟着自动定（浅字配黑边、
     * 深字配白边），这时候三个色值和描边色都不再由用户改。
     */
    colorMode: 'fixed' | 'cover'
    /** 封面色加深 / 变浅 -100~100（负=加深，正=变浅） */
    coverTint: number
  }
  /**
   * 歌词样式：四个开关互相独立，可以任意组合。
   * 多行滚动是所有样式的地基，不再作为可选项。
   */
  view: {
    /** 歌词旋转：以对齐那一侧为圆心，上下句模糊后叠在当前句下面 */
    rotate: boolean
    /** 歌词翻译：每句下面挂一行译文 */
    translation: boolean
    /** 逐字高亮：拿到逐字时间轴时按字点亮 */
    karaoke: boolean
  }
  /**
   * 音频可视化（BETA）。数据来自 WASAPI loopback 采集系统输出，
   * 不是为了"精确分析"，是为了让词板跟着音乐动。
   *
   * 没开任何一项时 Rust 侧完全不建采集流，等于这个功能不存在。
   */
  viz: {
    /** 总开关：关掉就停掉采集线程 */
    on: boolean
    /** 音乐响应：一排跟着声音跳的柱子 */
    /**
     * 基线位置：bar = 贴进度条（进度条关闭回退居中）；
     * center = 当前播放行；top / bottom = 词板上下边缘
     */
    wavePos: 'bar' | 'top' | 'center' | 'bottom'
    /**
     * 歌词隐藏时（无歌词 / 暂停自动隐藏）的可视化位置。
     * same = 沿用上面的「位置」不变。
     */
    wavePosHidden: 'top' | 'center' | 'bottom' | 'bar' | 'same'
    /** -80~80 px，叠在基线位置上 */
    waveOffset: number
    /** 柱子往哪边跳 */
    waveDir: 'up' | 'down' | 'both'
    /** 宽度百分比 60~100，100 = 跟随词板 */
    waveWidth: number
    /** 段数 16~96 */
    waveBands: number
    /** 柱宽占每格的比例 20~100（%） */
    barWidth: number
    /** 最高高度：能量满格时柱子多高（px） */
    barMaxH: number
    /** 最低高度：没声音时柱子还有多高（px） */
    barMinH: number
    /** 透明度 0~100 */
    waveAlpha: number
    /** 取色：单色 / 彩色（从左到右彩虹渐变）/ 从封面取色（自动加深） */
    waveColorMode: 'fixed' | 'rainbow' | 'cover'
    /** 彩色渐变滚动速度 0~100（0 = 不滚动） */
    waveScroll: number
    /** 从封面取色时的加深 / 变浅 -100~100（负=加深，正=变浅） */
    coverTint: number
    waveColor: string
    /** 峰值残留：峰值缓慢下落，不立刻归零 */
    wavePeak: boolean
    /** 响应：跟手 = 释放快，柔和 = 释放慢 */
    smooth: 'follow' | 'soft'
  }
  glass: {
    tint: string
    alpha: number
    /** 背景常显：锁定或鼠标离开词板时也显示背景（默认关） */
    always: boolean
    /** 从封面自动取色；开启后 tint 不生效，没有封面时用中灰 */
    autoColor: boolean
  }
  behavior: {
    autostart: boolean
    alwaysOnTop: boolean
    locked: boolean
    /** 无播放 / 当前媒体没有歌词时，把词板整个窗口藏起来 */
    hideWhenIdle: boolean
    /** 暂停超过指定时间后自动隐藏（只是不画，窗口仍在，不挡点击） */
    hideOnPause: boolean
    /** 暂停多久后隐藏（秒）。用户手填，10~3600 之间收敛 */
    pauseDelaySec: number
    /**
     * 暂停隐藏后，鼠标在词板上悬停够设定时长就恢复显示（锁定/未锁定都生效）；
     * 移开后延迟约 0.6 秒重新隐藏。关着时沿用旧逻辑（未锁定时悬停即恢复，锁定后等重新播放）。
     */
    hideOnPauseHover: boolean
    /** 悬停恢复需要的停留时长（秒），0~30，可带小数 */
    hideOnPauseHoverSec: number
    /** 暂停自动隐藏时，除了歌词之外还要一起隐藏哪些项 */
    hideOnPauseParts: {
      /** 封面 */
      cover: boolean
      /** 歌名歌手 */
      meta: boolean
      /** 媒体控件 */
      media: boolean
      /** 进度条 */
      progress: boolean
      /** 音频可视化 */
      viz: boolean
    }
  }
  /** 歌词信息：词板上的曲名与封面 */
  info: {
    show: boolean
    /** 信息栏位置：词板顶部 / 底部 */
    pos: 'top' | 'bottom'
    /**
     * 封面：是否显示 + 在哪一侧。
     * 以前是 `cover: left|right|hidden` 三选一，现在拆成"开关 + 位置"两件事 ——
     * 跟媒体控件的部件开关一个逻辑，关掉时位置项一起收起来。
     */
    coverOn: boolean
    coverSide: 'left' | 'right'
    /** 歌名 / 歌手各自开关（两项都关 = 只剩封面） */
    titleOn: boolean
    artistOn: boolean
    /** 文本在剩余空间里左 / 中 / 右对齐 */
    text: 'left' | 'center' | 'right'
    /**
     * 信息文字颜色。词板背景可能是任何颜色（尤其开了封面取色），
     * 文字用固定的浅色会在浅底上糊掉，所以给用户一个可调项。
     */
    color: string
    /** 没有歌词时，信息栏和控件停在哪一侧 */
    emptyPos: 'top' | 'bottom'
  }
  /** 媒体操控控件：上一曲 / 播放暂停 / 下一曲 + 进度条 */
  media: {
    show: boolean
    /**
     * 进度条位置。`follow` = 跟着歌词信息走（同侧时让到内侧）。
     */
    bar: 'top' | 'bottom' | 'follow'
    /** 显示时机：一直显示 / 只在鼠标悬停词板时显示 */
    mode: 'always' | 'hover'
    /**
     * 文本位置被隐藏时，控件自己站哪一侧。
     * 文本显示时控件固定贴在文本的反侧，这一项不生效。
     */
    side: 'left' | 'right'
    /** 锁定时控件仍可点（只有「一直显示」时可选） */
    lockedClickable: boolean
    /**
     * 锁定可点时要求"光标在词板上停够时间"才放行点击，防止划过时误触。
     * 关掉就是老行为：一碰到控件就能点。
     */
    clickDelay: boolean
    /** 上面那个延迟，秒 */
    clickDelaySec: number
    /**
     * 控件底色跟随封面取色。关着时是固定的暗色底。
     * 开着时取封面主色，并自动与词板背景拉开明暗差，避免糊成一片。
     */
    tint: boolean
    /** 进度条跟随封面取色。关着时是白色（主题色，不可手动改） */
    barTint: boolean
    /** 四个部件各自的开关。至少要留一个，否则控件等于没开 */
    parts: {
      prev: boolean
      toggle: boolean
      next: boolean
      bar: boolean
    }
  }
  /**
   * 任务栏歌词（BETA）：在任务栏空白处显示当前一句。
   *
   * 关闭时 Rust 侧连窗口都不创建（WebView2 一个都不多），开了才有那 ~50MB。
   */
  tray: {
    on: boolean
    /** 跟随哪块屏：主屏 / 词板所在屏（第一版只支持这两种） */
    monitor: 'primary' | 'board'
    /** 自动避让任务栏图标：开着就自己找空档，关掉按 position 摆固定段落 */
    autoAvoid: boolean
    /** 固定段落（autoAvoid 关掉时生效） */
    position: 'left' | 'center' | 'right'
    /** 显示范围预览：给词条画底色和边框，方便确认实际宽度 / 位置 */
    debug: boolean
    /** 最大宽度（逻辑像素） */
    maxWidth: number
    /** 水平微调 */
    offsetX: number
    showTitle: boolean
    showArtist: boolean
    showLyric: boolean
    fontFamily: string
    fontSize: number
    fontWeight: number
    color: string
    /** 字色来源：单色 / 跟着封面走 */
    colorMode: 'fixed' | 'cover'
    /** 是否画整条的圆角底色 */
    backdrop: boolean
    /** 底色（#rrggbb） */
    backdropColor: string
    /** 底色只在鼠标悬停时显示 */
    backdropHover: boolean
    /** 底色不透明度 0..1 */
    backdropOpacity: number
    align: 'left' | 'center' | 'right'
    /** 单行 / 双行（当前句 + 下一句） */
    lines: 'single' | 'double'
    /** 双行时第二行优先显示翻译（没有翻译就退回下一句） */
    transSecond: boolean
    /** 显示专辑封面 */
    cover: boolean
    /** 封面在左 / 右 */
    coverSide: 'left' | 'right'
    /** 歌名 / 歌手摆哪：auto = 靠近歌词（跟对齐走），left / right = 固定 */
    infoPos: 'auto' | 'left' | 'right'
    /** 鼠标停留 0.3 秒后显示媒体控件 */
    media: boolean
    /** 超长处理 */
    scroll: 'scroll' | 'ellipsis' | 'shrink'
    /** 换句动画 */
    anim: 'fade' | 'slide' | 'none'
    /** 滑动方向：up 向上（新句从下面进来）/ down / left / right */
    animDir: 'up' | 'down' | 'left' | 'right'
    /** 没有歌词时 */
    noLyric: 'hide' | 'title'
    /** 左右留白（避开任务栏两端） */
    padX: number
    /** 可用宽度小于这个值就这一句不显示 */
    minWidth: number
    /** 没有在播放时关掉（不留一条空白条） */
    hideIdle: boolean
    /** 暂停后隐藏 */
    pauseHide: boolean
    /** 暂停多久后隐藏（秒）—— 跟歌词面板的「隐藏延迟」同一个口径、同一个输入框 */
    pauseDelaySec: number
  }
  lyric: {
    offsetMs: number
    /**
     * 播放来源播放器（SMTC 的 AUMID）。空串 = 自动：谁在播就用谁。
     * 存 AUMID 而不是显示名，播放器改名/换语言也不影响对应关系。
     */
    player: string
    /** 锁定已选择的播放器：它退出后不退回自动，读不到就当没有播放 */
    pinPlayer: boolean
    /**
     * 实验性：音频检测辅助验证（默认关闭）。
     * 读取当前播放器音频会话的输出电平，区分"播放器只是没刷新进度"和"缓冲/没出声"。
     */
    audioProbe: boolean
    /**
     * 标题清洗（实验性设置，默认开）。
     * 关掉后搜索歌词时原样使用播放器报的歌名/歌手，不再剥站点后缀/书名号/括注/装饰词。
     */
    titleClean: boolean
    /** 网易云增强（实验性）：BetterNCM 数据桥的安装与启用状态 */
    ncmEnhance: NcmEnhanceSettings
    /**
     * 词源列表。数组顺序 = 优先级（上面优先），`enabled` 决定这次搜不搜。
     * 启用的源全搜，但**优先级优先**：从上往下第一个能对上这首歌的源说了算，
     * 它取不出歌词才顺延；全都不够格时才按分数兜底。
     */
    sources: LyricSource[]
    /**
     * 手动选过的候选，按曲目记：key = `歌名\u0001歌手`（和 Rust 的 track_key 一致），
     * value = `词源id|歌名|歌手`。没有记录 = 按分数自动挑。
     *
     * 存成"表"而不是一个格子，是因为切歌、重启之后还要能认回来。
     * 表的大小跟随歌词缓存上限（见 cacheLimit），只留最近写入的 N 条。
     */
    picks: Record<string, string>
    /**
     * 手动匹配：这首歌自动匹配不出来（歌名/歌手本身就错）时，用户自己搜一次
     * 并把结果钉在这一首上。按曲目记，key 同 `picks`。
     *
     * 和 `picks` 的分工：`matches` 决定"搜什么"，`picks` 决定"自动搜出来的选哪条"。
     * 有 matches 时忽略 picks。
     */
    matches: Record<string, { title: string; artist: string; pick: string }>
    /**
     * 歌词缓存上限（首）。0 = 不限制。超了按"最久没用过"淘汰。
     * 设这个值只是给缓存和 picks 表定个顶，不参与播放逻辑。
     */
    cacheLimit: number
  }
  /** 歌词下载：只影响「下载」页存出来的文件名 */
  download: {
    /** `artist-title` = 歌手 - 歌名；`title-artist` = 歌名 - 歌手 */
    nameFmt: 'artist-title' | 'title-artist'
  }
  /** 软件更新下载：分段下载与断点续传 */
  update: {
    /** 分段下载开关（默认关：单连接；关着也能断点续传） */
    segmented: boolean
    /** 分段数 2~8，仅分段下载开启时生效 */
    segments: number
  }
  /**
   * 游戏模式（BETA）：前台命中标记过的程序时，临时改掉几项行为。
   * 标记按完整路径存，退出软件后保留，下次启动照样生效。
   *
   * 下面这组是**全局**设置；每个标记程序默认继承它，也可以单独覆盖
   * （`GameApp.useGlobal = false` + `GameApp.over`）。
   */
  game: GameOverrides & { marked: GameApp[] }
}

/** 游戏模式可被"单个程序覆盖"的那几项（全局与覆盖共用同一个形状） */
export interface GameOverrides {
  /** 命中时自动锁定词板（平时没锁也锁上） */
  autoLock: boolean
  /** 命中时把背景收起来（覆盖「背景常显」） */
  hideBg: boolean
  /** 命中时禁用媒体控件，免得全屏游戏里误触 */
  disableMedia: boolean
  /** 命中时把歌曲信息条收起来 */
  hideInfo: boolean
  /** hideInfo 打开时生效：只藏封面 */
  hideCover: boolean
  /** hideInfo 打开时生效：只藏文本 */
  hideText: boolean
  /** 命中时暂停音频可视化（默认关，由用户自己决定要不要降载） */
  pauseViz: boolean
  /** 命中时把任务栏歌词关掉 */
  hideTray: boolean
  /** 命中时把整个词板调成半透明 */
  opacityOn: boolean
  /** 1~255，直接对窗口 alpha 用（整窗，含亚克力底） */
  opacity: number
}

const GAME_KEYS: (keyof GameOverrides)[] = [
  'autoLock',
  'hideBg',
  'disableMedia',
  'hideInfo',
  'hideCover',
  'hideText',
  'pauseViz',
  'hideTray',
  'opacityOn',
  'opacity',
]

/** 一个被标记为"游戏/勿打扰"的程序 */
export interface GameApp {
  /** exe 完整路径，作为唯一标识（同名不同目录算两个） */
  path: string
  /** 文件名，列表里显示用 */
  name: string
  /** 这个程序在前台时把词板关掉 */
  hide: boolean
  /** 用全局那套游戏设置（默认）。false = 用下面的 over */
  useGlobal: boolean
  /** 单独覆盖项：只存"这个程序改过的那几项"，缺的回落到全局 */
  over?: Partial<GameOverrides>
}

export const DEFAULTS: AppSettings = {
  board: { on: true },
  window: { width: 640, height: 230 },
  appearance: {
    fontFamily: 'Microsoft YaHei UI',
    fontSize: 30,
    fontWeight: 600,
    currentScale: 1.12,
    lineHeight: 54,
    blurStep: 0.7,
    blurMax: 2.2,
    fadeStep: 0.12,
    align: 'center',
    vAlign: 'center',
    autoFit: true,
    autoWrap: false,
    shadow: 0.55,
    shadowColor: '#000000',
    strokeWidth: 0,
    strokeColor: '#0a0a0c',
    colorCurrent: '#ffffff',
    colorOther: '#c9c9c4',
    colorHighlight: '#7fd4ff',
    colorMode: 'fixed',
    coverTint: 0,
  },
  view: { rotate: false, translation: false, karaoke: false },
  viz: {
    on: false,
    wavePos: 'bar',
    wavePosHidden: 'same',
    waveOffset: 0,
    waveDir: 'up',
    waveWidth: 100,
    waveBands: 96,
    barWidth: 30,
    barMaxH: 64,
    barMinH: 4,
    waveAlpha: 30,
    waveColorMode: 'fixed',
    waveScroll: 40,
    coverTint: -35,
    waveColor: '#7fd4ff',
    wavePeak: false,
    smooth: 'soft',
  },
  glass: { tint: '#14141a', alpha: 0.42, always: false, autoColor: false },
  behavior: {
    autostart: false,
    alwaysOnTop: true,
    locked: false,
    hideWhenIdle: false,
    hideOnPause: false,
    pauseDelaySec: 60,
    hideOnPauseHover: false,
    hideOnPauseHoverSec: 1,
    hideOnPauseParts: { cover: false, meta: false, media: false, progress: false, viz: false },
  },
  info: {
    show: false,
    pos: 'top',
    coverOn: true,
    coverSide: 'left',
    titleOn: true,
    artistOn: true,
    text: 'left',
    color: '#ffffff',
    emptyPos: 'top',
  },
  media: {
    show: false,
    bar: 'bottom',
    mode: 'hover',
    side: 'right',
    lockedClickable: false,
    clickDelay: true,
    clickDelaySec: 0.6,
    tint: false,
    barTint: false,
    parts: { prev: true, toggle: true, next: true, bar: true },
  },
  tray: {
    on: false,
    monitor: 'primary',
    autoAvoid: true,
    position: 'center',
    debug: false,
    maxWidth: 480,
    offsetX: 0,
    showTitle: false,
    showArtist: false,
    showLyric: true,
    fontFamily: 'Microsoft YaHei UI',
    fontSize: 13,
    fontWeight: 500,
    color: '#ffffff',
    colorMode: 'fixed',
    backdrop: false,
    backdropColor: '#16161a',
    backdropHover: false,
    backdropOpacity: 0.88,
    align: 'left',
    scroll: 'scroll',
    anim: 'fade',
    animDir: 'up',
    lines: 'single',
    transSecond: false,
    cover: false,
    coverSide: 'left',
    infoPos: 'auto',
    media: false,
    noLyric: 'title',
    padX: 12,
    minWidth: 160,
    hideIdle: true,
    pauseHide: false,
    pauseDelaySec: 3,
  },
  lyric: {
    offsetMs: 0,
    player: '',
    pinPlayer: false,
    audioProbe: false,
    titleClean: true,
    ncmEnhance: {
      enabled: false,
      installed: false,
      pluginDir: '',
      pluginPath: '',
      pluginVersion: '',
      ncmVersion: '',
      bnVersion: '',
    },
    sources: BUILTIN_SOURCES.map((s) => ({ ...s })),
    picks: {},
    matches: {},
    cacheLimit: 200,
  },
  download: { nameFmt: 'artist-title' },
  update: { segmented: false, segments: 4 },
  game: {
    marked: [],
    autoLock: false,
    hideBg: false,
    disableMedia: false,
    pauseViz: false,
    hideTray: false,
    hideInfo: false,
    hideCover: true,
    hideText: true,
    opacityOn: false,
    opacity: 200,
  },
}

const KEY = 'lyricsfloat.settings.v3'
/** 改名（歌词板 -> LyricsFloat）前的存储键，首次读到就顺手迁到新键 */
const OLD_KEY = 'lyricboard.settings.v3'

/** 先读新键，没有就看看老键（迁移一次，之后只认新键） */
function readRaw(): string | null {
  try {
    const raw = localStorage.getItem(KEY)
    if (raw) return raw
    const old = localStorage.getItem(OLD_KEY)
    if (old) {
      localStorage.setItem(KEY, old)
      localStorage.removeItem(OLD_KEY)
      return old
    }
  } catch {
    /* ignore */
  }
  return null
}

/**
 * 老版本用 `view.mode` 一个枚举选样式，现在拆成四个独立开关。
 * 读到旧结构就按原来的语义映射过来，存量配置不至于白丢：
 * 指针排布 -> 旋转，双语原文 -> 翻译，逐字 KTV / 双行卡农 -> 逐字高亮，
 * 卡片模式 -> 歌词信息。单行聚焦与纯文本是删掉的形式，退回默认（全关）。
 */
function migrate(raw: Record<string, unknown>): Record<string, unknown> {
  const view = raw.view as Record<string, unknown> | undefined
  if (!view || typeof view.mode !== 'string') return raw

  const mode = view.mode
  const card = (raw.card ?? {}) as Record<string, unknown>

  view.rotate = mode === 'pivot'
  view.translation = mode === 'bilingual' || view.showTranslation === true
  view.karaoke = mode === 'karaoke' || mode === 'duet'
  raw.info = {
    show: mode === 'card',
    pos: card.title === 'bottom' ? 'bottom' : 'top',
    cover: card.cover ?? 'left',
    text: card.title === 'hidden' ? 'hidden' : 'left',
  }
  delete view.mode
  delete view.showTranslation
  delete raw.card
  return raw
}

/**
 * 旧版「歌词信息」只有 title = top/bottom/hidden 一项，且改它会连封面一起
 * 整条搬走。现在拆成三项：位置（整条上/下）、封面（左/右/无）、
 * 文本位置（左/中/右/无）。
 *
 * 迁移按原语义走：title=bottom -> 位置在底部；title=hidden 原意是
 * "不要文字只留封面"，对应 文本位置=不显示。
 */
function fixInfo(raw: Record<string, unknown>): void {
  const info = raw.info as Record<string, unknown> | undefined
  if (!info) return
  // 更早的版本只有 title = top|bottom|hidden
  if (typeof info.title === 'string') {
    const t = info.title
    info.pos = t === 'bottom' ? 'bottom' : 'top'
    info.text = t === 'hidden' ? 'left' : 'left'
    if (t === 'hidden') {
      info.titleOn = false
      info.artistOn = false
    }
    delete info.title
  }
  // 上一版：cover = left|right|hidden、text = left|center|right|hidden
  // 现在拆成"开关 + 位置"，这里按原语义搬过去，存量配置不至于白丢。
  if (typeof info.cover === 'string') {
    info.coverOn = info.cover !== 'hidden'
    info.coverSide = info.cover === 'right' ? 'right' : 'left'
    delete info.cover
  }
  if (typeof info.text === 'string' && info.text === 'hidden') {
    info.titleOn = false
    info.artistOn = false
    info.text = 'left'
  }
}

/**
 * 按默认值的形状重建一份设置：
 * - 缺字段用默认值补（老版本存的设置没有新字段）
 * - 多出来的字段丢掉（radius / lines 这些已经删掉的项不该继续躺在文件里）
 */
function prune(base: unknown, val: unknown): unknown {
  if (!base || typeof base !== 'object' || Array.isArray(base)) {
    if (typeof val === typeof base) return val
    return base
  }
  const b = base as Record<string, unknown>
  const v = (val && typeof val === 'object' ? val : {}) as Record<string, unknown>
  // 默认值是空对象 = 开放字典（目前只有按曲目记的手选表），键不固定，原样留下
  if (Object.keys(b).length === 0 && !Array.isArray(val)) {
    return JSON.parse(JSON.stringify(v))
  }
  const out: Record<string, unknown> = {}
  for (const k of Object.keys(b)) {
    out[k] = k in v ? prune(b[k], v[k]) : JSON.parse(JSON.stringify(b[k]))
  }
  return out
}

/** 外部来的设置（存盘 / 导入）统一走：迁移 -> 按形状重建 -> 收敛旧数值 */
/**
 * 旧版 `lyric.source`（空串 = 自动 / 某个词源 id）→ 词源列表。
 * 存过某个源的，把它挪到最前面，其余保持默认顺序。
 */
function migrateSources(raw: Record<string, unknown>): void {
  const ly = raw.lyric as Record<string, unknown> | undefined
  if (!ly || Array.isArray(ly.sources)) return
  const old = typeof ly.source === 'string' ? ly.source : ''
  const list = BUILTIN_SOURCES.map((s) => ({ ...s }))
  if (old) {
    const i = list.findIndex((s) => s.id === old)
    if (i > 0) list.unshift(...list.splice(i, 1))
  }
  ly.sources = list
  delete ly.source
}

/**
 * 旧版「同时隐藏歌词信息与控件」是一个开关（hideMediaOnPause）：
 * 开 = 封面/歌名歌手/媒体控件/进度条/音频可视化全藏，关 = 都不藏。
 * 拆成五项自选后按原语义映射过去。
 */
function migratePauseHide(raw: Record<string, unknown>): void {
  const b = raw.behavior as Record<string, unknown> | undefined
  if (!b) return
  if (typeof b.hideMediaOnPause === 'boolean' && b.hideOnPauseParts === undefined) {
    const all = b.hideMediaOnPause
    b.hideOnPauseParts = { cover: all, meta: all, media: all, progress: all, viz: all }
  }
  delete b.hideMediaOnPause
}

function adopt(raw: unknown): AppSettings {
  const obj = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {}
  const migrated = migrate(obj)
  fixInfo(migrated)
  migrateSources(migrated)
  migratePauseHide(migrated)
  return tame(prune(DEFAULTS, migrated) as AppSettings)
}

/**
 * 旧版本的默认值会把邻居行模糊/淡出到看不见（旧公式第三行只剩 0.04 不透明度）。
 * 存量设置里存着这些数值，光改 DEFAULTS 追不回来，读盘时统一收一下。
 */
function tame(s: AppSettings): AppSettings {
  const a = s.appearance
  a.blurStep = Math.max(0, Math.min(a.blurStep, 1.5))
  a.blurMax = Math.max(0, Math.min(a.blurMax, 2.5))
  a.fadeStep = Math.max(0.02, Math.min(a.fadeStep, 0.2))
  // 自动缩小 / 自动换行二选一，两个都开时按换行算
  if (a.autoWrap) a.autoFit = false
  // 旋转样式没有"居中"这种画法：圆心必须落在某一侧，
  // 存量的 center（老版本允许）统一收到左边。
  if (s.view.rotate && a.align === 'center') a.align = 'left'

  // 下载命名格式只认两种，导入的配置里写了别的一律回默认
  if (s.download.nameFmt !== 'title-artist') s.download.nameFmt = 'artist-title'

  // 更新下载分段：分段数限制在 2~8，非法值回默认 4
  s.update.segmented = !!s.update.segmented
  const sg = Math.round(Number(s.update.segments))
  s.update.segments = Number.isFinite(sg) ? Math.min(8, Math.max(2, sg)) : 4

  // 锁定可点的防误触延迟：0~30 秒（0 = 不延迟）
  s.media.clickDelay = s.media.clickDelay !== false
  const cd = Number(s.media.clickDelaySec)
  s.media.clickDelaySec = Number.isFinite(cd) ? Math.min(30, Math.max(0, cd)) : 0.6

  // 字色来源 / 加深程度
  if (!['fixed', 'cover'].includes(a.colorMode)) a.colorMode = 'fixed'
  a.coverTint = Math.min(100, Math.max(-100, Math.round(Number(a.coverTint) || 0)))

  // 游戏模式：标记列表逐项校验（导入的配置可能是手写的），透明度夹到 1~255
  const rawMarked = Array.isArray(s.game.marked) ? s.game.marked : []
  const marked: GameApp[] = []
  for (const it of rawMarked) {
    if (!it || typeof it.path !== 'string' || !it.path.trim()) continue
    if (marked.some((x) => x.path.toLowerCase() === it.path.toLowerCase())) continue
    const name =
      typeof it.name === 'string' && it.name.trim()
        ? it.name
        : it.path.split(/[\\/]/).filter(Boolean).pop() || it.path
    // 单独覆盖项：只留认识的键，值按全局那套收一遍，避免导入的怪值把界面搞乱
    let over: Partial<GameOverrides> | undefined
    if (it.over && typeof it.over === 'object' && !Array.isArray(it.over)) {
      over = {}
      for (const k of GAME_KEYS) {
        const v = (it.over as Record<string, unknown>)[k]
        if (v === undefined) continue
        if (k === 'opacity') {
          over.opacity = Math.min(255, Math.max(1, Math.round(Number(v) || 200)))
        } else if (typeof v === 'boolean') {
          // 逐键赋值：TS 的联合赋值在这里绕不过去
          ;(over as Record<string, unknown>)[k] = v
        }
      }
    }
    // 覆盖项缺的键用全局值补齐：界面上是整组开关，缺字段会显示成"关"，
    // 一碰就写进设置，等于把用户没碰过的项偷偷改掉
    if (over) {
      for (const k of GAME_KEYS) {
        if ((over as Record<string, unknown>)[k] === undefined) {
          ;(over as Record<string, unknown>)[k] = (s.game as unknown as Record<string, unknown>)[k]
        }
      }
    }
    marked.push({
      path: it.path,
      name,
      hide: it.hide === true,
      useGlobal: it.useGlobal !== false,
      ...(over ? { over } : {}),
    })
  }
  s.game.marked = marked
  s.game.opacity = Math.min(255, Math.max(1, Math.round(s.game.opacity || 200)))

  // 悬停恢复的停留时长：0~30 秒，允许小数
  s.behavior.hideOnPauseHover = s.behavior.hideOnPauseHover === true
  {
    const hs = Number(s.behavior.hideOnPauseHoverSec)
    s.behavior.hideOnPauseHoverSec = Number.isFinite(hs) ? Math.min(30, Math.max(0, hs)) : 1
  }

  // 暂停隐藏的可选项：只认五个布尔键，导入的怪值一律当 false
  {
    const hp = s.behavior.hideOnPauseParts
    hp.cover = hp.cover === true
    hp.meta = hp.meta === true
    hp.media = hp.media === true
    hp.progress = hp.progress === true
    hp.viz = hp.viz === true
  }

  // 音频可视化：数值夹到合法区间，枚举不认识就回默认（导入的 json 可能是手写的）
  const v = s.viz
  v.waveOffset = Math.min(160, Math.max(-160, Math.round(Number(v.waveOffset) || 0)))
  v.waveWidth = Math.min(100, Math.max(60, Math.round(Number(v.waveWidth) || 100)))
  v.waveBands = Math.min(96, Math.max(16, Math.round(Number(v.waveBands) || 40)))
  v.barWidth = Math.min(100, Math.max(20, Math.round(Number(v.barWidth) || 68)))
  v.barMaxH = Math.min(200, Math.max(12, Math.round(Number(v.barMaxH) || 64)))
  v.barMinH = Math.min(60, Math.max(0, Math.round(Number(v.barMinH) || 4)))
  if (v.barMinH > v.barMaxH) v.barMinH = v.barMaxH
  v.waveAlpha = Math.min(100, Math.max(0, Math.round(Number(v.waveAlpha ?? 30))))
  if (!['fixed', 'rainbow', 'cover'].includes(v.waveColorMode)) v.waveColorMode = 'fixed'
  v.waveScroll = Math.min(100, Math.max(0, Math.round(Number(v.waveScroll ?? 40))))
  v.coverTint = Math.min(100, Math.max(-100, Math.round(Number(v.coverTint ?? -35))))
  if (!['bar', 'top', 'center', 'bottom'].includes(v.wavePos)) v.wavePos = 'bar'
  if (!['top', 'center', 'bottom', 'bar', 'same'].includes(v.wavePosHidden)) {
    v.wavePosHidden = 'same'
  }
  if (!['up', 'down', 'both'].includes(v.waveDir)) v.waveDir = 'up'
  if (v.smooth !== 'follow') v.smooth = 'soft'
  if (typeof v.waveColor !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(v.waveColor)) {
    v.waveColor = '#7fd4ff'
  }

  // 词源：丢掉形状不对的条目，内置源缺了就补回末尾 —— 内置源不可删，
  // 导入的 json 里少一个也不该让歌词搜索直接失效
  const raw = Array.isArray(s.lyric.sources) ? s.lyric.sources : []
  const list: LyricSource[] = []
  for (const it of raw) {
    if (!it || typeof it.id !== 'string') continue
    if (it.kind !== 'local' && it.kind !== 'builtin' && it.kind !== 'custom') continue
    if (list.some((x) => x.id === it.id)) continue
    if (it.kind === 'custom') {
      const custom = tameCustom((it as LyricSource).custom)
      if (!custom) continue
      list.push({
        id: it.id,
        kind: 'custom',
        name: String(it.name || '自定义').trim().slice(0, 60) || '自定义',
        custom,
        enabled: it.enabled !== false,
      })
      continue
    }
    list.push({
      id: it.id,
      kind: it.kind,
      name: String(it.name || (it.kind === 'local' ? '本地' : it.id)),
      path: it.kind === 'local' ? String(it.path || '') : undefined,
      enabled: it.enabled !== false,
    })
  }
  for (const b of BUILTIN_SOURCES) {
    if (!list.some((x) => x.id === b.id)) list.push({ ...b })
  }
  s.lyric.sources = list

  // 手选表：键是曲目身份、值是候选 id。导入的配置可能是手写的，形状不对就丢。
  const rawPicks = (s.lyric.picks ?? {}) as Record<string, unknown>
  const picks: Record<string, string> = {}
  for (const [k, v] of Object.entries(rawPicks)) {
    if (typeof v === 'string' && v.trim()) picks[k] = v
  }
  // 手动匹配表：三个字段都得有，缺一个就整条丢掉
  const rawMatches = (s.lyric.matches ?? {}) as Record<string, unknown>
  const matches: Record<string, { title: string; artist: string; pick: string }> = {}
  for (const [k, v] of Object.entries(rawMatches)) {
    const m = v as { title?: unknown; artist?: unknown; pick?: unknown } | null
    if (!m || typeof m !== 'object') continue
    const title = typeof m.title === 'string' ? m.title.trim() : ''
    const artist = typeof m.artist === 'string' ? m.artist.trim() : ''
    const pick = typeof m.pick === 'string' ? m.pick : ''
    if (!title || !pick) continue
    matches[k] = { title, artist, pick }
  }
  s.lyric.cacheLimit = Math.max(0, Math.min(9999, Math.round(Number(s.lyric.cacheLimit) || 0)))
  s.lyric.audioProbe = !!s.lyric.audioProbe
  s.lyric.titleClean = s.lyric.titleClean !== false
  {
    const n = s.lyric.ncmEnhance
    n.enabled = n.enabled === true
    n.installed = n.installed === true
    n.pluginDir = typeof n.pluginDir === 'string' ? n.pluginDir.slice(0, 500) : ''
    n.pluginPath = typeof n.pluginPath === 'string' ? n.pluginPath.slice(0, 500) : ''
    n.pluginVersion = typeof n.pluginVersion === 'string' ? n.pluginVersion.slice(0, 40) : ''
    n.ncmVersion = typeof n.ncmVersion === 'string' ? n.ncmVersion.slice(0, 40) : ''
    n.bnVersion = typeof n.bnVersion === 'string' ? n.bnVersion.slice(0, 40) : ''
    if (!n.installed) n.enabled = false
  }

  // 任务栏歌词：数值夹紧，枚举不认识就回默认
  const tr = s.tray
  tr.maxWidth = Math.min(800, Math.max(200, Math.round(Number(tr.maxWidth) || 480)))
  tr.offsetX = Math.min(200, Math.max(-200, Math.round(Number(tr.offsetX) || 0)))
  tr.fontSize = Math.min(24, Math.max(10, Math.round(Number(tr.fontSize) || 13)))
  tr.fontWeight = Math.min(900, Math.max(300, Math.round(Number(tr.fontWeight) || 500)))
  tr.padX = Math.min(80, Math.max(0, Math.round(Number(tr.padX) || 12)))
  tr.minWidth = Math.min(400, Math.max(60, Math.round(Number(tr.minWidth) || 160)))
  if (tr.monitor !== 'board') tr.monitor = 'primary'
  // 老版本 position 里的 'auto' 是"自动避让"本身，拆成独立开关后迁移过去
  const legacyAuto = (tr.position as string) === 'auto'
  if (legacyAuto) tr.position = 'center'
  if (!['left', 'center', 'right'].includes(tr.position)) tr.position = 'center'
  tr.autoAvoid = legacyAuto ? true : tr.autoAvoid !== false
  // 显示范围预览已删除（和底色重叠）：老配置里残留的 true 一律关掉
  tr.debug = false
  if (!['left', 'center', 'right'].includes(tr.align)) tr.align = 'left'
  if (!['fixed', 'cover'].includes(tr.colorMode)) tr.colorMode = 'fixed'
  if (typeof tr.color !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(tr.color)) tr.color = '#ffffff'
  tr.backdrop = tr.backdrop === true
  if (typeof tr.backdropColor !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(tr.backdropColor)) {
    tr.backdropColor = '#16161a'
  }
  tr.backdropHover = tr.backdropHover === true
  const bo = Number(tr.backdropOpacity)
  tr.backdropOpacity = Number.isFinite(bo) ? Math.min(1, Math.max(0, bo)) : 0.88
  if (!['scroll', 'ellipsis', 'shrink'].includes(tr.scroll)) tr.scroll = 'scroll'
  if (!['fade', 'slide', 'none'].includes(tr.anim)) tr.anim = 'fade'
  if (!['up', 'down', 'left', 'right'].includes(tr.animDir)) tr.animDir = 'up'
  if (!['single', 'double'].includes(tr.lines)) tr.lines = 'single'
  if (!['left', 'right'].includes(tr.coverSide)) tr.coverSide = 'left'
  tr.transSecond = tr.transSecond === true
  tr.cover = tr.cover === true
  tr.media = tr.media === true
  tr.pauseDelaySec = Math.min(3600, Math.max(1, Math.round(Number(tr.pauseDelaySec) || 3)))
  if (tr.noLyric !== 'hide') tr.noLyric = 'title'
  if (typeof tr.color !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(tr.color)) tr.color = '#ffffff'
  // 两张表都比上限长（老版本没上限、或用户调小了上限）就丢最早写进来的那几条。
  // 放在 tame 里做：设置页每 900ms 会把磁盘上的那份 pull 回来，只在内存里裁一次会被它盖回去。
  const cap = s.lyric.cacheLimit
  if (cap > 0) {
    for (const map of [picks, matches] as Record<string, unknown>[]) {
      const keys = Object.keys(map)
      for (let i = 0; i < keys.length - cap; i++) delete map[keys[i]]
    }
  }
  s.lyric.picks = picks
  s.lyric.matches = matches
  return s
}

function load(): AppSettings {
  try {
    const raw = readRaw()
    if (!raw) return JSON.parse(JSON.stringify(DEFAULTS))
    return adopt(JSON.parse(raw))
  } catch {
    return JSON.parse(JSON.stringify(DEFAULTS))
  }
}

export const settings = reactive<AppSettings>(load())

/**
 * 曲目身份。必须和 Rust 的 `track_key` 完全一致（用 \u0001 分隔，
 * 免得「A - B」这种歌名把分隔符撞出来）。
 */
export function trackKey(title: string, artist: string): string {
  return `${title}\u0001${artist}`
}

/** 这首歌手动选的是哪一条；空串 = 没选，按分数自动挑 */
export function pickOf(title: string, artist: string): string {
  return settings.lyric.picks[trackKey(title, artist)] || ''
}

/** 手动匹配记录：这首歌该用哪组关键词、点中的是哪一条 */
export interface ManualMatch {
  title: string
  artist: string
  pick: string
}

/** 这首歌有没有手动匹配记录；没有就是自动匹配 */
export function matchOf(title: string, artist: string): ManualMatch | null {
  return settings.lyric.matches[trackKey(title, artist)] || null
}

/**
 * 两张表超出缓存上限时，丢掉最早写进来的那几条。
 *
 * JS 对象的字符串键按插入顺序遍历，`delete` 再赋值就等于"挪到队尾"，
 * 所以表尾就是最近动过的。曲目身份里带 \u0001，不可能是整数键，
 * 不用担心被引擎重排成"数字键优先"。
 */
export function trimTables(): void {
  const cap = settings.lyric.cacheLimit
  if (cap <= 0) return
  for (const map of [settings.lyric.picks, settings.lyric.matches] as Record<string, unknown>[]) {
    const keys = Object.keys(map)
    for (let i = 0; i < keys.length - cap; i++) delete map[keys[i]]
  }
}

/** 记住某首歌手选的候选。id 传空串 = 撤销手选，回到自动打分。 */
export function setPick(title: string, artist: string, id: string): void {
  const k = trackKey(title, artist)
  delete settings.lyric.picks[k]
  if (id) settings.lyric.picks[k] = id
  trimTables()
}

/**
 * 记住/清除这首歌的手动匹配。
 *
 * 钉住之后：搜索用这里的关键词，歌词用这里的候选，自动的 `picks` 暂时让位；
 * 清掉（传 null）就回到完全的自动匹配。
 */
export function setMatch(
  title: string,
  artist: string,
  m: { title: string; artist: string; pick: string } | null,
): void {
  const k = trackKey(title, artist)
  delete settings.lyric.matches[k]
  if (m && m.pick) {
    settings.lyric.matches[k] = { title: m.title, artist: m.artist, pick: m.pick }
  }
  trimTables()
}

let saving = false
let lastSerialized = ''

/**
 * 落盘钩子。store 只管内存与 localStorage，
 * exe 同目录的 json 由 persist.ts 注册进来写 —— 这样 store 不依赖 Tauri。
 */
let fileWriter: ((json: string) => void) | null = null

export function setFileWriter(fn: ((json: string) => void) | null): void {
  fileWriter = fn
}

/** 把外部设置（导入的备份 / 磁盘上的文件）合并进来，缺失字段用默认值补齐 */
export function adoptSettings(raw: unknown): boolean {
  if (!raw || typeof raw !== 'object') return false
  Object.assign(settings, adopt(raw))
  saveSettings()
  return true
}

/** 本地缓存里到底有没有存过设置（用来决定"要不要拿磁盘上的文件覆盖"） */
export function hasLocalSettings(): boolean {
  try {
    return readRaw() !== null
  } catch {
    return false
  }
}

export function settingsSnapshot(): string {
  return JSON.stringify(settings, null, 2)
}

export function saveSettings(): void {
  if (saving) return
  saving = true
  try {
    const text = JSON.stringify(settings)
    if (text !== lastSerialized) {
      lastSerialized = text
      localStorage.setItem(KEY, text)
      fileWriter?.(text)
    }
  } catch {
    /* 配额满等情况直接忽略，内存里的设置依然生效 */
  }
  saving = false
}

/** 应用另一窗口写入的设置（设置页改完 -> 词板立即跟着变） */
export function pullSettings(): void {
  try {
    const raw = readRaw()
    if (!raw || raw === lastSerialized) return
    lastSerialized = raw
    Object.assign(settings, adopt(JSON.parse(raw)))
  } catch {
    /* ignore */
  }
}

export function resetSettings(): void {
  Object.assign(settings, JSON.parse(JSON.stringify(DEFAULTS)))
  saveSettings()
}

export interface Runtime {
  locked: boolean
  revealed: boolean
  /** 暂停隐藏期间的悬停恢复状态（Rust 悬停轮询按停留时长判定后推送） */
  pauseHover: boolean
  /** 网易云增强当前是否接管（来自播放 tick 的 ncm_active） */
  ncmActive: boolean
  preview: boolean
  playing: boolean
  time: number
  /** 采样时刻的估算进度（秒）：进度条与歌词同源 */
  position: number
  /** SMTC 原始上报进度（秒）：设置页诊断"进度不走时是不是播放器没给数" */
  rawPosition: number
  duration: number
  doc: LyricDoc | null
  loading: boolean
  /**
   * 正在向曲库搜索（含换源后的重新搜索）。
   *
   * 搜索期间设置页的词源按钮会锁住 —— 连点时几个请求同时跑，谁先回来谁覆盖，
   * 结果就变成"切过去的那次搜索没生效"。超时兜底在 player.ts 里。
   */
  searching: boolean
  trackTitle: string
  trackArtist: string
  trackAlbum: string
  /** 当前歌词来自哪个播放器（显示名，例如 CloudMusic） */
  trackApp: string
  /** 当前曲目封面（data URL），取不到时为空串 */
  trackCover: string
  /** 从封面取到的主色（#rrggbb）；没有封面时为空串，界面用中灰兜底 */
  coverColor: string
  source: string
  /** 当前歌词来自哪个曲库（netease / lrclib / lrccx） */
  sourceId: string
  /** 没有播放器 / 找不到歌词时的提示 */
  notice: string
  /** 右键菜单是否展开（仅词板窗口） */
  menuOpen: boolean
  /** 游戏模式：当前前台是不是用户标记过的程序 */
  gameOn: boolean
  /** 命中的程序名（为空表示没有命中） */
  gameName: string
  /** 命中的程序完整路径（用来找这个程序的单独设置） */
  gamePath: string
  /** 命中的程序是否要求"开启时关闭词板" */
  gameHide: boolean
}

/**
 * 音频可视化数据（每帧 30 次）。
 *
 * 故意**不放进 `runtime`**：reactive 对象每帧赋值会让整棵组件树重新求值，
 * 30fps 下白烧 CPU。这里用普通对象，Viz 组件在自己的 rAF 里读它。
 */
export const vizData: { frame: VizFrame | null; level: number } = { frame: null, level: 0 }

/** 音乐响应画布每边的留白 */
export const VIZ_PAD = 6

/**
 * 画布高度：由「最高高度」和跳动方向推出来。
 *
 * Board 要用它算基线位置（canvas 顶边 = 基线 ± 半个画布），Viz 要用它设画布尺寸，
 * 两边必须完全一致，否则柱子会被画布裁掉或者浮在离基线很远的地方。
 * 上下双向跳动时两侧各要一份最高高度，所以是两倍。
 */
export function vizCanvasHeight(v: AppSettings['viz']): number {
  const maxH = Math.max(12, v.barMaxH)
  const body = v.waveDir === 'both' ? maxH * 2 : maxH
  return Math.round(body + VIZ_PAD * 2)
}

export const runtime = reactive<Runtime>({
  locked: false,
  revealed: false,
  pauseHover: false,
  ncmActive: false,
  preview: false,
  playing: false,
  time: 0,
  position: 0,
  rawPosition: 0,
  duration: 0,
  doc: null,
  loading: false,
  searching: false,
  trackTitle: '',
  trackArtist: '',
  trackAlbum: '',
  trackApp: '',
  trackCover: '',
  coverColor: '',
  source: '',
  sourceId: '',
  notice: '',
  menuOpen: false,
  /** 游戏模式：当前前台是不是标记过的程序（Rust 侧推送） */
  gameOn: false,
  gameName: '',
  gamePath: '',
  /** 命中的程序是否要求"关闭词板" */
  gameHide: false,
})

/**
 * 取游戏模式下某项行为的**生效值**。
 *
 * 默认全部继承全局；某个标记程序关掉「使用全局设置」后，
 * 只有它自己改过的那几项覆盖，其余仍然回落全局 ——
 * 这样以后全局加新项，老配置也不会缺字段。
 */
export function gameOpt<K extends keyof GameOverrides>(k: K): GameOverrides[K] {
  const path = runtime.gamePath.toLowerCase()
  const app = path ? settings.game.marked.find((a) => a.path.toLowerCase() === path) : undefined
  if (app && !app.useGlobal && app.over && app.over[k] !== undefined) {
    return app.over[k] as GameOverrides[K]
  }
  return settings.game[k]
}

/** 是否显示玻璃底。显形状态由 Rust 的悬停轮询决定（设置页打开时会强制显形） */
export function glassVisible(): boolean {
  return !runtime.locked && runtime.revealed
}

export function isTauriEnv(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}
