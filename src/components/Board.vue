<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import LyricStage from './LyricStage.vue'
import MediaBar from './MediaBar.vue'
import MediaProgress from './MediaProgress.vue'
import Viz from './Viz.vue'
import {
  settings,
  runtime,
  glassVisible,
  vizData,
  VIZ_PAD,
  vizCanvasHeight,
  gameOpt,
} from '../core/store'
import {
  applyBoard,
  isTauri,
  openSettings,
  quitApp,
  savePosition,
  onMoved,
  setLocked,
  setBoardAlpha,
  setGlassColor,
  setClickDelay,
  setPauseHover,
  setMediaClickable,
  setMediaRects,
  startDragging,
} from '../core/bridge'

const revealed = computed(() => glassVisible())

/** 背景色：「从封面取色」开着就用封面主色，没有封面时用中灰 */
const glassTint = computed(() => {
  if (!settings.glass.autoColor) return settings.glass.tint
  return runtime.coverColor || '#808080'
})

/**
 * 游戏模式覆写的两项：
 * - 背景常显：命中时强制收起（设置里开着也不显示）
 * - 独立不透明度：1~255，命中且开启时顶替 settings.glass.alpha
 */
const gameOn = computed(() => runtime.gameOn)
const glassAlways = computed(() => settings.glass.always && !(gameOn.value && gameOpt('hideBg')))
/**
 * 整窗不透明度：游戏模式开着「词板不透明度」时用它，否则 255。
 *
 * 走窗口 alpha 而不是 CSS opacity —— 词板开着「背景常显」时底下是系统亚克力，
 * CSS 只会让玻璃层更透、露出那块亚克力，看着反而更实。
 */
const boardAlpha = computed(() =>
  gameOn.value && gameOpt('opacityOn')
    ? Math.min(255, Math.max(1, gameOpt('opacity')))
    : 255,
)

const glassStyle = computed(() => ({
  background: `rgba(${hexToRgb(glassTint.value)}, ${settings.glass.alpha})`,
}))

/**
 * 背景色变了就通知 Rust 换亚克力底色。
 * 走 `set_glass_color` 而不是 `apply_board`：后者会顺带 resize，
 * 换歌时（取色变了）会闪一下。
 */
watch(
  () => [glassTint.value, settings.glass.alpha] as const,
  ([tint, alpha]) => {
    if (isTauri) void setGlassColor(tint, alpha)
  },
)

// 游戏模式的整窗不透明度：进/出游戏、拖滑块都要重新下发
watch(boardAlpha, (a) => {
  if (isTauri) void setBoardAlpha(a)
})

function hexToRgb(hex: string): string {
  const h = hex.replace('#', '')
  const full =
    h.length === 3
      ? h
          .split('')
          .map((c) => c + c)
          .join('')
      : h
  const n = parseInt(full, 16)
  if (Number.isNaN(n)) return '20, 20, 26'
  return `${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}`
}

/** #rgb / #rrggbb -> [r, g, b] */
function rgbOf(hex: string): [number, number, number] {
  const h = hex.replace('#', '')
  const full = h.length === 3 ? h.split('').map((c) => c + c).join('') : h
  const n = parseInt(full, 16)
  if (Number.isNaN(n)) return [128, 128, 128]
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255]
}

/** 感知亮度（0~1），够用来判断"两个颜色会不会糊在一起" */
function luma([r, g, b]: [number, number, number]): number {
  return (0.299 * r + 0.587 * g + 0.114 * b) / 255
}

function toHex([r, g, b]: [number, number, number]): string {
  return `#${[r, g, b].map((v) => v.toString(16).padStart(2, '0')).join('')}`
}

/**
 * 取色时自动躲开词板背景。
 *
 * 深色封面配深色背景、浅色配浅色，控件会"糊在背景里看不见"。这里比一下亮度，
 * 差得不够就按背景的反方向推（背景暗就提亮，背景亮就压暗）。
 */
function standOut(color: string, bg: string, gap = 0.26): [number, number, number] {
  const fg = rgbOf(color)
  const bgL = luma(rgbOf(bg))
  const fgL = luma(fg)
  if (Math.abs(fgL - bgL) >= gap) return fg
  const dir = bgL < 0.5 ? 1 : -1
  const target = Math.min(1, Math.max(0, bgL + dir * gap))
  const k = fgL > 0.02 ? target / fgL : 1
  return fg.map((v) => Math.min(255, Math.max(0, Math.round(v * k)))) as [number, number, number]
}

const mediaStyle = computed(() => {
  const t = cardText.value
  const leftSide = t === 'hidden' ? mediaSideLeft.value : t === 'right'
  const style: Record<string, string | number> = { order: mediaOrder.value }
  // 文本显示时由 meta 的 flex:1 把控件顶到另一侧；文本不显示时没有那个撑开的
  // 元素，得自己用 auto margin 顶过去。
  if (t === 'hidden' && !leftSide) style.marginLeft = 'auto'
  if (t === 'hidden' && leftSide) style.marginRight = 'auto'
  return style
})
const accentHex = computed(() =>
  toHex(standOut(runtime.coverColor || '#8a8f9c', glassTint.value)),
)

/**
 * 控件底色。默认是固定的暗色块；开启跟随取色时用封面色，
 * 先压暗一档（按钮是"底"，不能比上面的图标还亮），再确保和词板背景分得开。
 */
const mediaBtnBg = computed(() => {
  if (!settings.media.tint) return 'rgba(0, 0, 0, 0.30)'
  const raw = runtime.coverColor || '#8a8f9c'
  const dark = rgbOf(raw).map((v) => Math.round(v * 0.7)) as [number, number, number]
  const [r, g, b] = standOut(toHex(dark), glassTint.value, 0.16)
  return `rgba(${r}, ${g}, ${b}, 0.66)`
})

/** 进度条颜色：不开取色就是白色（不可手改） */
const progressColor = computed(() => (settings.media.barTint ? accentHex.value : '#ffffff'))

async function toggleLock() {
  if (isTauri) {
    const { toggleLocked } = await import('../core/bridge')
    const next = await toggleLocked()
    runtime.locked = next ?? !runtime.locked
  } else {
    runtime.locked = !runtime.locked
    void setLocked(runtime.locked)
  }
  runtime.menuOpen = false
}

/* --------------------------------------------------------------- 拖动 */

async function onPointerDown(e: PointerEvent) {
  if (e.button !== 0) return
  const el = e.target as HTMLElement
  if (el.closest('button, .ctx')) return
  // 未显形时窗口是穿透的，也不该拖动
  if (!revealed.value) return
  await startDragging(e)
}

/* --------------------------------------------------------- 右键菜单 */

function onContextMenu(e: MouseEvent) {
  e.preventDefault()
  runtime.menuOpen = !runtime.menuOpen
}

function closeMenu() {
  runtime.menuOpen = false
}

function openSettingsFromMenu() {
  runtime.menuOpen = false
  void openSettings()
}

function quitFromMenu() {
  runtime.menuOpen = false
  void quitApp()
}

/* --------------------------------------------------------------- 位置 */

let offMoved: (() => void) | null = null
let saveTimer: ReturnType<typeof setTimeout> | null = null

/** 窗口尺寸变了，控件矩形跟着变，锁定时可点要靠它才算得准 */
function onResize(): void {
  void nextTick(reportRects)
}

onMounted(async () => {
  window.addEventListener('resize', onResize)
  void nextTick(reportRects)
  if (!isTauri) return
  // 窗口尺寸以 settings 为准，挂载时对齐一次
  void applyBoard(settings)
  void setBoardAlpha(boardAlpha.value)
  offMoved = await onMoved(() => {
    if (saveTimer) clearTimeout(saveTimer)
    saveTimer = setTimeout(() => void savePosition(), 500)
  })
  window.addEventListener('blur', closeMenu)
})

onBeforeUnmount(() => {
  window.removeEventListener('resize', onResize)
  offMoved?.()
  if (saveTimer) clearTimeout(saveTimer)
  window.removeEventListener('blur', closeMenu)
})

const stageDoc = computed(() => runtime.doc)

/**
 * 舞台时间。歌词加载期间（换歌了但新歌词还没拉回来）冻住不动。
 *
 * 新歌词要联网拉，没播放过的歌要 1~2 秒，这期间 `runtime.doc` 还是上一首的。
 * 若让时间继续走，旧歌词会跟着新歌的进度往上滚 —— 看着就像"歌词根本没换，
 * 只是在乱滚"。冻住之后旧歌词原地停着，等新 doc 到位再一次性切过去。
 *
 * `loadLyric` 里 `runtime.doc = ...` 和 `runtime.loading = false` 是同一段同步代码，
 * 中间没有 await，所以不存在"新 doc 已经上了、loading 还是 true"的中间帧：
 * 渲染时两者总是一起变，doc 一换时间就跟着恢复。
 * 加载失败或没有歌词时 loading 也会变 false，不会把自己冻死。
 */
const stageTime = ref(runtime.time)
watch(
  () => [runtime.time, runtime.loading] as const,
  ([t, loading]) => {
    if (!loading) stageTime.value = t
  },
)

/* ------------------------------------------------------- 暂停自动隐藏 */

/**
 * 暂停一段时间后不画歌词（窗口还在、仍然穿透，只是看不见）。
 *
 * 不做窗口级 hide：那样会把"无播放时关闭词板"的停放状态、悬停轮询全搅在一起，
 * 而且恢复时还要重新走一遍显形流程。这里只是 CSS 不透明度，恢复是即时的。
 */
const pausedHidden = ref(false)
let pauseTimer: number | null = null

function clearPauseTimer(): void {
  if (pauseTimer !== null) {
    clearTimeout(pauseTimer)
    pauseTimer = null
  }
}

/** 悬停恢复过：鼠标离开（Rust 已按宽限延迟后才报）直接收起，不用再等一遍暂停延迟 */
let wokeByHover = false

/** 暂停隐藏的悬停恢复：只有开着「暂停时隐藏歌词与控件」才让 Rust 做光标检测 */
watch(
  () => [settings.behavior.hideOnPause, settings.behavior.hideOnPauseHover, settings.behavior.hideOnPauseHoverSec] as const,
  ([on, hover, sec]) => {
    if (isTauri) void setPauseHover(on && hover, Math.round(Math.max(0, sec) * 1000))
  },
  { immediate: true },
)

/**
 * 暂停隐藏的重置规则：
 * - 开着「鼠标悬停时恢复」：停够设定时长（Rust 判定后推 pauseHover）就恢复显示，
 *   锁定/未锁定都生效；鼠标移开延迟约 0.6 秒后重新隐藏
 * - 关着：旧逻辑 —— 非锁定时鼠标移到词板上（revealed）立即恢复，锁定后等重新播放
 */
watch(
  () => [
    runtime.playing,
    runtime.pauseHover,
    settings.behavior.hideOnPause,
    settings.behavior.hideOnPauseHover,
    settings.behavior.pauseDelaySec,
    !!stageDoc.value,
    runtime.locked,
    settings.behavior.hideOnPauseHover ? false : revealed.value,
  ] as const,
  ([playing, pauseHoverNow, on, hoverOn, sec, hasDoc, , revealNow]) => {
    clearPauseTimer()
    if (!on || playing || !hasDoc) {
      wokeByHover = false
      pausedHidden.value = false
      return
    }
    if (hoverOn) {
      if (pauseHoverNow) {
        wokeByHover = true
        pausedHidden.value = false
        return
      }
      if (wokeByHover) {
        wokeByHover = false
        pausedHidden.value = true
        return
      }
      if (pausedHidden.value) return
      const ms = Math.max(1, sec) * 1000
      pauseTimer = window.setTimeout(() => {
        // 倒计时期间光标一直停在词板上（Rust 已经报过 pauseHover）：保持恢复显示
        if (runtime.pauseHover) {
          wokeByHover = true
          pausedHidden.value = false
          return
        }
        pausedHidden.value = true
      }, ms)
      return
    }
    wokeByHover = false
    if (revealNow && !runtime.locked) {
      pausedHidden.value = false
      return
    }
    if (pausedHidden.value) return
    const ms = Math.max(1, sec) * 1000
    pauseTimer = window.setTimeout(() => {
      pausedHidden.value = true
    }, ms)
  },
  { immediate: true },
)

/** 锁定时不看鼠标（revealed 恒假），所以这里不再跟着 revealed 收起 */
const pausedLyricsHidden = computed(() => pausedHidden.value)

/* ------------------------------------------------------------ 歌词信息 */

/**
 * 「显示歌词信息」三项独立：整条在顶部/底部、封面在文字左/右、
 * 文本在剩余空间里左/中/右。三项都关时整条不占位。
 *
 * 26.12_25 起封面 / 歌名 / 歌手各自是**开关**（跟媒体控件的部件开关一个逻辑）：
 * 关掉就收起来、连带把没用的位置项收进设置页，而不是留一个"不显示"选项。
 */
const infoOn = computed(() => settings.info.show)

/**
 * 游戏模式命中且开了「隐藏歌曲信息」时，按设置把封面/文本当成"隐藏"处理。
 * 两项都藏起来就退化成纯歌词（进度条挂在信息栏上，也会跟着不显示）。
 */
const gameHideInfo = computed(() => runtime.gameOn && gameOpt('hideInfo'))
const cardPos = computed(() => settings.info.pos)
const coverOn = computed(() => infoOn.value && settings.info.coverOn && !(gameHideInfo.value && gameOpt('hideCover')))
const titleOn = computed(() => infoOn.value && settings.info.titleOn)
const artistOn = computed(() => infoOn.value && settings.info.artistOn)
const metaOn = computed(
  () => (titleOn.value || artistOn.value) && !(gameHideInfo.value && gameOpt('hideText')),
)
/** 兼容旧的"隐藏"语义：位置上仍然是 left/right/hidden 三态 */
const cardCover = computed(() =>
  coverOn.value ? settings.info.coverSide : 'hidden',
)
const cardText = computed(() => (metaOn.value ? settings.info.text : 'hidden'))
/** 只剩歌名或只剩歌手时，那一行要独占整个信息栏的高度（不然会贴在最上面） */
const metaSingle = computed(() => !(titleOn.value && artistOn.value))

/* ------------------------------------------------------------ 媒体控件 */

// 游戏模式里禁用控件：全屏游戏时误触到就麻烦了
const mediaOn = computed(
  () => settings.media.show && !(runtime.gameOn && gameOpt('disableMedia')),
)
const mediaParts = computed(() => settings.media.parts)

/**
 * 文本隐藏时控件站哪一侧。
 *
 * 以前是"看封面在哪，控件就去反侧"：封面也隐藏时没有参照物，只能永远待在右边，
 * 用户想把它挪到左边无路可走。现在文本隐藏时由 `media.side` 说了算。
 */
const mediaSideLeft = computed(() => settings.media.side === 'left')

/** 三个按钮里只要还有一个开着，按钮组就要渲染 */
const mediaBarOn = computed(
  () =>
    mediaOn.value &&
    (mediaParts.value.prev || mediaParts.value.toggle || mediaParts.value.next),
)
/**
 * 进度条是媒体控件的第四个部件，**不挂在「显示歌词信息」上**：
 * 只开进度条（信息栏关掉）也要能显示 —— 它自己就是一条独立的东西。
 */
const mediaProgressOn = computed(() => mediaOn.value && mediaParts.value.bar)

/**
 * 信息栏这一条要不要渲染：歌词信息那三项有任何一个在，或者媒体控件有按钮，
 * 都要占这一条。只开进度条时这条**不出现**，进度条自己按 barOrder 摆 ——
 * 以前它跟着信息栏一起被 v-if 掉，位置还留着，顶部就是一块空白。
 */
const cardHead = computed(
  () =>
    (infoOn.value && (coverOn.value || metaOn.value)) ||
    mediaBarOn.value,
)

/** hover 模式：只有鼠标停在词板上时控件才显形 */
const mediaHoverOnly = computed(() => settings.media.mode === 'hover')

/**
 * 媒体控件开着时文本不再允许居中 —— 控件要贴在文本的反侧，
 * 文本居中就没地方摆了（设置页里那一项也会被禁用）。
 */
const effectiveText = computed(() => {
  const t = cardText.value
  return mediaOn.value && t === 'center' ? 'left' : t
})

/**
 * 按钮组在文本的反侧：文本左 -> 控件右；文本右 -> 控件左。
 *
 * 但**封面永远占最外侧**（最左或最右），控件只能排在封面内侧：
 * - 封面在左、控件也在左 -> 封面 0、控件 1（不能把控件排到 0，否则封面被挤到里面）
 * - 封面在右、控件在右 -> 控件 3、封面 4
 * 文本隐藏时按封面反侧摆控件，省得和封面抢同一侧。
 */
const mediaOrder = computed(() => {
  const t = cardText.value
  const leftSide = t === 'hidden' ? mediaSideLeft.value : t === 'right'
  if (leftSide) return cardCover.value === 'left' ? 1 : 0
  return cardCover.value === 'right' ? 3 : 4
})

/**
 * 信息栏实际停在哪一侧。
 *
 * 有歌词时用用户设的 `pos`；没歌词时（只有信息栏 + 控件留在屏幕上）用 `emptyPos` ——
 * 无歌词状态常常是"歌刚切、歌词还没回来"或纯音乐，此时按歌词位置摆反而更别扭。
 */
const headSide = computed(() =>
  stageDoc.value ? settings.info.pos : settings.info.emptyPos,
)

/**
 * 信息栏顺序：舞台固定 0，所以顶部必须是负数。
 * 之前用 top=1 / bottom=3，结果"顶部"永远排到舞台后面 —— 只剩底部能用。
 */
const headOrder = computed(() => (headSide.value === 'top' ? -2 : 2))

/**
 * 进度条顺序。规则是「同侧时让到内侧，异侧时贴边」：
 * - 顶部：-1（信息栏在顶部时自然落在它下面，信息在底部时贴面板顶）
 * - 底部：1（信息栏在底部时落在它上面，信息在顶部时贴面板底）
 * - 跟随：跟信息栏同侧，所以直接按信息栏的位置算
 */
const barOrder = computed(() => {
  const bar = settings.media.bar === 'follow' ? headSide.value : settings.media.bar
  return bar === 'top' ? -1 : 1
})

/**
 * 把控件的实际位置报给 Rust。
 *
 * 锁定且允许点击时，窗口不整体穿透，改由 WM_NCHITTEST 按这些矩形放行 ——
 * 不报的话 Rust 不知道控件在哪，只能整窗穿透，按钮就点不动。
 */
function reportRects(): void {
  if (!isTauri) return
  const dpr = window.devicePixelRatio || 1
  const rects: [number, number, number, number][] = []
  for (const sel of ['.media-bar', '.mprogress']) {
    const el = document.querySelector(sel) as HTMLElement | null
    if (!el) continue
    const r = el.getBoundingClientRect()
    if (r.width <= 0 || r.height <= 0) continue
    rects.push([
      Math.round(r.left * dpr),
      Math.round(r.top * dpr),
      Math.round(r.right * dpr),
      Math.round(r.bottom * dpr),
    ])
  }
  void setMediaRects(rects)
}

/**
 * 只有「一直显示 + 锁定可点」组合才有意义：
 * hover 模式下锁定时控件本来就不显形，让点击生效等于留一块隐形热区。
 * 游戏模式禁用控件、信息栏关掉时控件压根没渲染，同样不能算可点 ——
 * 否则 Rust 会拿着一份过期的矩形继续放行点击，词板上就多出一块点不穿的洞。
 */
const mediaClickable = computed(
  () => mediaOn.value && settings.media.mode === 'always' && settings.media.lockedClickable,
)

watch(
  mediaClickable,
  (on) => {
    if (isTauri) void setMediaClickable(on)
    void nextTick(reportRects)
  },
  { immediate: true },
)

/** 锁定可点的防误触延迟：光标要在词板上停够这么久，点击才落到控件上 */
watch(
  () => [settings.media.clickDelay, settings.media.clickDelaySec] as const,
  ([on, sec]) => {
    if (isTauri) void setClickDelay(on ? Math.round(sec * 1000) : 0)
  },
  { immediate: true },
)

// 位置相关的设置一变就要重新上报（文本/封面位置改了，控件会挪地方）；
// 控件整体显隐（游戏模式禁用、信息栏关掉）也要重报，把旧矩形清空
watch(
  () => [cardPos.value, cardText.value, cardCover.value, settings.media.bar, mediaOn.value] as const,
  () => void nextTick(reportRects),
)

/** 没有封面时整块按文本位置对齐 */
const headStyle = computed(() => {
  const color = { '--info-color': settings.info.color }
  if (cardCover.value !== 'hidden') return color
  const t = cardText.value
  return {
    ...color,
    justifyContent: t === 'center' ? 'center' : t === 'right' ? 'flex-end' : 'flex-start',
  }
})

const metaStyle = computed(() => ({
  textAlign: effectiveText.value === 'hidden' ? 'left' : effectiveText.value,
}))

/** 播放器给了封面就铺上去，没给就保持默认的渐变色块 */
const coverStyle = computed(() =>
  runtime.trackCover ? { backgroundImage: `url(${runtime.trackCover})` } : undefined,
)


/* --------------------------------------------------------- 音频可视化 */

const boardEl = ref<HTMLElement | null>(null)
const contentEl = ref<HTMLElement | null>(null)
/** 音乐响应的基线在内容区里的 y —— Canvas 顶边由它和画布高度推出来 */
const vizTop = ref(0)

/**
 * 算音乐响应的基线。位置规则（用户定的）：
 * - bar：贴进度条；进度条被关掉/藏起来时回退到"当前播放行"
 * - center：当前播放行
 * - top / bottom：内容区上下边缘
 * 之后统一叠加 waveOffset，再按画布高度把 Canvas 顶边推出来。
 */
function calcVizTop(): void {
  const content = contentEl.value
  if (!content || !settings.viz.on) return
  const cr = content.getBoundingClientRect()
  if (cr.height < 2) return
  const barEl = content.querySelector('.mprogress') as HTMLElement | null
  // 舞台的垂直中心 = 当前行所在的位置。**不要**去量 `.line.is-current`：
  // 换句时那一行做的是 translateY 动画，量到的矩形每秒都在动，柱子就跟着上下抖
  // （用户说的"居中时跟着歌词滚动"就是这么来的）。
  const stageEl = content.querySelector('.stage-wrap') as HTMLElement | null

  const midOf = (el: HTMLElement | null, fallback: number): number => {
    if (!el) return fallback
    const r = el.getBoundingClientRect()
    if (r.width < 1 && r.height < 1) return fallback
    return r.top + r.height / 2 - cr.top
  }

  // 歌词不可见时（无歌词 / 暂停自动隐藏收起歌词）可以换一个位置；
  // 选了「原位置」（same）或歌词正常显示时，仍按原「位置」设置
  const lyricsGone = pausedLyricsHidden.value || !stageDoc.value
  const pos =
    lyricsGone && settings.viz.wavePosHidden !== 'same'
      ? settings.viz.wavePosHidden
      : settings.viz.wavePos
  let y: number
  switch (pos) {
    case 'top':
      y = 0
      break
    case 'bottom':
      y = cr.height
      break
    case 'center':
      y = midOf(stageEl, cr.height / 2)
      break
    default: {
      // 跟随进度条；进度条被关掉时回退到居中（舞台中心）
      const barVisible = !!barEl && barEl.offsetParent !== null
      y = barVisible ? midOf(barEl, cr.height / 2) : midOf(stageEl, cr.height / 2)
    }
  }
  y += settings.viz.waveOffset
  const dir = settings.viz.waveDir
  const canvasH = vizCanvasHeight(settings.viz)
  const top =
    dir === 'up' ? y - canvasH : dir === 'down' ? y - VIZ_PAD : y - canvasH / 2
  const next = Math.round(top)
  if (next !== vizTop.value) vizTop.value = next
}

let vizPosTimer: ReturnType<typeof setInterval> | null = null
onMounted(() => {
  vizPosTimer = setInterval(calcVizTop, 120)
})

onBeforeUnmount(() => {
  if (vizPosTimer) clearInterval(vizPosTimer)
})

/** 信息栏挪到底部时，锁定按钮也换到右上角，别和底部那行挤在一起 */
const lockOnTop = computed(() => cardHead.value && headSide.value === 'bottom')
</script>

<template>
  <div
    ref="boardEl"
    class="board"
    :class="{
      revealed,
      locked: runtime.locked,
      'glass-always': glassAlways,
      'pause-hidden': pausedLyricsHidden,
      'pause-hide-cover': pausedLyricsHidden && settings.behavior.hideOnPauseParts.cover,
      'pause-hide-meta': pausedLyricsHidden && settings.behavior.hideOnPauseParts.meta,
      'pause-hide-media': pausedLyricsHidden && settings.behavior.hideOnPauseParts.media,
      'pause-hide-progress': pausedLyricsHidden && settings.behavior.hideOnPauseParts.progress,
      'pause-hide-viz': pausedLyricsHidden && settings.behavior.hideOnPauseParts.viz,
    }"
    @pointerdown="onPointerDown"
    @contextmenu="onContextMenu"
  >
    <div class="glass" :style="glassStyle"></div>

    <div
      ref="contentEl"
      class="content"
      :class="{ 'card-mode': cardHead, 'media-hover': mediaHoverOnly }"
    >
      <div
        v-if="cardHead"
        class="card-head"
        :class="[`pos-${headSide}`, `cover-${cardCover}`]"
        :style="{ ...headStyle, order: headOrder }"
      >
        <div
          v-if="cardCover !== 'hidden'"
          class="cover"
          :class="{ 'has-img': !!runtime.trackCover }"
          :style="coverStyle"
        ></div>
        <div
          v-if="metaOn"
          class="meta"
          :class="{ single: metaSingle }"
          :style="metaStyle"
        >
          <div v-if="titleOn" class="title">{{ runtime.trackTitle || '未在播放' }}</div>
          <div v-if="artistOn" class="artist">{{ runtime.trackArtist || '等待播放器' }}</div>
        </div>
        <MediaBar
          v-if="mediaBarOn"
          class="media-slot"
          :style="mediaStyle"
          :bg="mediaBtnBg"
          :parts="mediaParts"
        />
      </div>

      <div class="stage-wrap">
        <LyricStage v-if="stageDoc" :lines="stageDoc.lines" :time="stageTime" />
      </div>

      <MediaProgress
        v-if="mediaProgressOn"
        class="mprogress"
        :style="{ order: barOrder }"
        :color="progressColor"
      />

      <Viz :viz="settings.viz" :top="vizTop" />
    </div>

    <button
      v-if="revealed"
      class="lock"
      :class="{ off: runtime.locked, top: lockOnTop }"
      :title="runtime.locked ? '解锁词板' : '锁定词板'"
      @click.stop="toggleLock"
    >
      <svg
        v-if="runtime.locked"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="1.7"
        stroke-linecap="round"
      >
        <rect x="4.5" y="10.5" width="15" height="10" rx="2.6" />
        <path d="M8 10.5V7a4 4 0 0 1 8 0v3.5" />
      </svg>
      <svg
        v-else
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="1.7"
        stroke-linecap="round"
      >
        <rect x="4.5" y="10.5" width="15" height="10" rx="2.6" />
        <path d="M8 10.5V7a4 4 0 0 1 7.6-1.4" />
      </svg>
    </button>

    <transition name="pop">
      <div v-if="runtime.menuOpen" class="ctx" @click.stop>
        <button @click="toggleLock">{{ runtime.locked ? '解锁词板' : '锁定词板' }}</button>
        <button @click="openSettingsFromMenu">打开设置…</button>
        <div class="sep"></div>
        <button class="danger" @click="quitFromMenu">退出</button>
      </div>
    </transition>
  </div>
</template>

<style scoped>
.board {
  position: relative;
  width: 100vw;
  height: 100vh;
  overflow: hidden;
  isolation: isolate;
  cursor: default;
}

/* 玻璃底：只有一层纯色填充。
   刻意不加 border / inset 描边 —— 那会在词板四周留一圈可见的边框；
   也刻意不用 backdrop-filter —— 透明窗口下它会强制图层合成成白底。
   模糊由系统的亚克力负责。 */
.glass {
  position: absolute;
  inset: 0;
  opacity: 0;
  pointer-events: none;
  transition: opacity 190ms ease;
  z-index: -1;
}

.board.revealed .glass {
  opacity: 1;
}

/* 背景常显：锁定或鼠标不在时也把背景留着（此时窗口是"看得见但点不到"） */
.board.glass-always .glass {
  opacity: 1;
}

.content {
  position: relative;
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
}

/* 舞台必须拿到「确定的高度」：里面的行数、居中位置都按真实高度算 */
.stage-wrap {
  flex: 1;
  min-height: 0;
  position: relative;
  /* 压住音乐响应的画布（canvas.viz 是 z-index: 1）：
     柱状图属于背景装饰，任何时候都不能盖在歌词上面 */
  z-index: 2;
}

/* 信息栏在底部时，整块排到舞台后面去（顺序由 inline order 决定，这里不写死） */

/* 封面在右：靠 order 排到最后，不用 row-reverse（反转会把控件的顺序也带着翻） */
/* 封面永远占最外侧：最左 0 / 最右 4，控件只能排进内侧 */
.card-head.cover-right .cover {
  order: 4;
}

.card-head.cover-left .cover {
  order: 0;
}

.card-head .meta {
  order: 2;
}

.card-head {
  display: flex;
  align-items: center;
  gap: 10px;
  height: 46px;
  flex: none;
  padding: 0 20px;
  box-sizing: border-box;
}

.cover {
  width: 32px;
  height: 32px;
  border-radius: 8px;
  background: linear-gradient(135deg, #3a3f52, #1d2030);
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.1);
  flex: none;
}

/* 真封面：铺满并居中裁切；描边保留一圈，浅色封面也能和玻璃底分开 */
.cover.has-img {
  background-size: cover;
  background-position: center;
  background-repeat: no-repeat;
}

.meta {
  min-width: 0;
  flex: 1;
  /* 歌名 / 歌手两行在 46px 的信息栏里居中；只显示一项时要占满整行高度，
     不能还挂在最上面（"高度独占一整行"） */
  display: flex;
  flex-direction: column;
  justify-content: center;
}

.meta.single {
  /* 只剩一行：垂直居中就是"独占整行"，行高也跟着撑开一点 */
  line-height: 1.5;
}

/* 媒体按钮组：位置由 inline order/margin 决定，这里只管不被压缩 */
.media-slot {
  flex: none;
}

/* hover 模式：鼠标不在词板上时控件淡出。
   锁定时本来就不显形，所以这条只在解锁态有实际效果。 */
.content.media-hover .media-slot,
.content.media-hover .mprogress {
  opacity: 0;
  pointer-events: none;
  transition: opacity 160ms ease;
}

.board.revealed .content.media-hover .media-slot,
.board.revealed .content.media-hover .mprogress {
  opacity: 1;
  pointer-events: auto;
}

/* 暂停超时：歌词必藏；封面 / 歌名歌手 / 媒体控件 / 进度条 / 音频可视化按设置逐项隐藏。
   逐项只淡出、保留占位，避免暂停时控件来回跳位。 */
.stage-wrap {
  transition: opacity 240ms ease;
}

.board.pause-hidden .stage-wrap {
  opacity: 0;
}

.cover,
.meta,
.media-slot,
.mprogress {
  transition: opacity 240ms ease;
}

.board.pause-hide-cover .cover,
.board.pause-hide-meta .meta,
.board.pause-hide-media .media-slot,
.board.pause-hide-progress .mprogress {
  opacity: 0;
  pointer-events: none;
}

.title {
  font-size: 13px;
  font-weight: 500;
  color: var(--info-color, #ffffff);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.artist {
  font-size: 11px;
  color: var(--info-color, #ffffff);
  opacity: 0.62;
  margin-top: 2px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.empty {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  padding: 0 24px;
}

.empty-text {
  font-size: 13px;
  color: rgba(255, 255, 255, 0.4);
  text-align: center;
  line-height: 1.6;
}

.lock {
  position: absolute;
  right: 10px;
  bottom: 9px;
  width: 26px;
  height: 26px;
  display: grid;
  place-items: center;
  border: none;
  border-radius: 7px;
  background: rgba(255, 255, 255, 0.09);
  color: rgba(255, 255, 255, 0.82);
  cursor: pointer;
  transition:
    background 140ms ease,
    color 140ms ease;
}

.lock:hover {
  background: rgba(255, 255, 255, 0.2);
  color: #fff;
}

/* 卡片标题在底部时，按钮让到右上角 */
.lock.top {
  top: 9px;
  bottom: auto;
}

.lock svg {
  width: 15px;
  height: 15px;
}

.ctx {
  position: absolute;
  right: 8px;
  bottom: 40px;
  min-width: 132px;
  padding: 5px;
  border-radius: 9px;
  background: rgba(26, 27, 33, 0.96);
  box-shadow:
    0 0 0 1px rgba(255, 255, 255, 0.09),
    0 12px 32px rgba(0, 0, 0, 0.5);
  display: flex;
  flex-direction: column;
  gap: 1px;
  z-index: 20;
}

.ctx button {
  height: 27px;
  padding: 0 9px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: rgba(255, 255, 255, 0.84);
  font-size: 12px;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}

.ctx button:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.ctx button.danger:hover {
  background: rgba(255, 92, 92, 0.18);
  color: #ff9d9d;
}

.sep {
  height: 1px;
  margin: 4px 6px;
  background: rgba(255, 255, 255, 0.08);
}

.pop-enter-active,
.pop-leave-active {
  transition:
    opacity 120ms ease,
    transform 120ms ease;
}

.pop-enter-from,
.pop-leave-to {
  opacity: 0;
  transform: translateY(4px) scale(0.98);
}

/* 音乐响应不受"显形"影响：词板静止隐形（没有背景）时也照样画 —— 用户要的是
   两种状态都看得到，柱子自己就是视觉主体。
   只有"暂停自动隐藏歌词"时跟着收，那时候整块歌词都不该出现。 */
:deep(canvas.viz) {
  transition: opacity 240ms ease;
}
.board.pause-hide-viz :deep(canvas.viz) {
  opacity: 0;
}

</style>
