<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import LyricStage from '../components/LyricStage.vue'
import AppPicker from '../components/AppPicker.vue'
import FontSelect from '../components/FontSelect.vue'
import RangeNum from '../components/RangeNum.vue'
import Collapse from '../components/Collapse.vue'
import ExpRow from '../components/ExpRow.vue'
import CustomSourceForm from '../components/CustomSourceForm.vue'
import AutoH from '../components/AutoH.vue'
import GameOpts from '../components/GameOpts.vue'
import {
  settings,
  runtime,
  saveSettings,
  resetSettings,
  pullSettings,
  trackKey,
  pickOf,
  setPick,
  matchOf,
  setMatch,
  trimTables,
  tameCustom,
} from '../core/store'
import { clock } from '../core/clock'
import { findLineIndex } from '../core/parser'
import { initPlayer, reapplyOffset, pushEngineConfig } from '../core/player'
import { exportSettingsFile, importSettingsFile, initSettingsFile } from '../core/persist'
import { ABOUT } from '../core/about'
import { lyricColors } from '../core/theme'
import { season, startSeasonPolling } from '../core/season'
import { useNumDraft } from '../core/useNumDraft'
import { installGlide } from '../core/glide'
import { applyBoardOn, applyTrayOn, trayCfgNow } from '../core/panelSync'
import { trayArtist, trayColor, trayText, trayTitle } from '../core/trayLine'
import type { LyricLine } from '../core/types'
import type { CustomSourceConfig, GameApp, GameOverrides, LyricSource } from '../core/store'
import type { PlayerInfo, NcmStatus } from '../core/bridge'
import type {
  CacheInfo,
  CandidateBoard,
  ForegroundInfo,
  LyricCandidate,
  LyricSourceSpec,
} from '../core/bridge'
import {
  appVersion,
  logBuild,
  checkUpdate,
  clearLyricCache,
  closeSettingsWindow,
  applyUpdate,
  cancelUpdate,
  dataDir,
  downloadLyric,
  downloadUpdate,
  exportLog,
  gameListProcesses,
  gameSetMarked,
  pickExePath,
  listenUpdateProgress,
  updateReady,
  discardUpdate,
  splashDone,
  lyricOutDir,
  openLyricOutDir,
  trayReposition,
  lyricCacheInfo,
  lyricCachePrune,
  lyricTerms,
  searchLyrics,
  pickLyricFolder,
  exportCustomSources,
  pickCustomSourcesImport,
  settingsImportFile,
  getAutostart,
  isTauri,
  lastCandidates,
  listFonts,
  listPlayers,
  minimizeSelf,
  onFileDrop,
  openDataDir,
  openUrl,
  peekBoard,
  quitApp,
  resetBoardPosition,
  setAlwaysOnTop,
  setAutostart,
  setGlassAlways,
  setLocked,
  setPlayerPin,
  setPlayerPref,
  setAudioProbe,
  setTitleClean,
  settingsPickImport,
  startDragging,
  ncmConfigure,
  ncmStatus,
  ncmCheckUpdate,
  listenSettingsShown,
  settingsWindowVisible,
  ncmInstallPlugin,
  ncmPickPluginDir,
  ncmPluginLocation,
  trayApply,
  boardHideIdleChanged,
  togglesGet,
  listenTogglesChanged,
} from '../core/bridge'

/** 常用字体（只显示系统里确实装了的），其余靠搜索 */
const CURATED = [
  'Microsoft YaHei UI',
  'Microsoft YaHei',
  'DengXian',
  'SimHei',
  'SimSun',
  'KaiTi',
  'FangSong',
  'HarmonyOS Sans SC',
  'Source Han Sans SC',
  'Noto Sans SC',
  'Segoe UI',
  'Arial',
  'Times New Roman',
  'Consolas',
]

const fonts = ref<string[]>([...CURATED])

const TABS = [
  { id: 'general', label: '通用' },
  // 歌词页里再分「来源」和「歌词下载」两块：下载本来就是歌词的一部分
  { id: 'lyrics', label: '歌词' },
  { id: 'look', label: '歌词面板' },
  { id: 'tray', label: '任务栏歌词' },
  // 判定靠盯前台窗口，且只在这批行为上做叠加，所以标 BETA 提醒一句
  { id: 'game', label: '游戏模式' },
  { id: 'about', label: '关于' },
] as const

const tab = ref<(typeof TABS)[number]['id']>('general')

/**
 * 换页首帧禁止子元素做 CSS 过渡：任务栏歌词页有几处 v-model 开关，
 * 挂载后才写入 checked，会从"关"滑到"开"播一遍动画（其它页用 :checked 没这问题）。
 * 首帧结束（两帧 rAF）后放开，正常操作开关的动画不受影响。
 */
const pgReady = ref(false)
function armPgReady(): void {
  requestAnimationFrame(() => requestAnimationFrame(() => (pgReady.value = true)))
}
watch(tab, () => {
  pgReady.value = false
  armPgReady()
})
onMounted(armPgReady)

/** 换页时整块内容被替换，滚动位置要跟着归零，否则新页直接从半中间开始 */
const scrollEl = ref<HTMLElement | null>(null)

/**
 * 滚动归零放在新页入场前，不能放在 watch(tab) 里。
 *
 * `mode="out-in"` 是"旧页先淡出 120ms，新页再进来"。在 watch 里立刻把
 * scrollTop 清 0，旧页还看得见，于是正在淡出的那一屏会先"啪"地跳回顶部，
 * 看起来就像卡了一下。等旧页撤掉、新页要入场时再清，用户看到的就是
 * 新页从顶部开始淡入。
 */
function onPaneEnter(): void {
  if (scrollEl.value) scrollEl.value.scrollTop = 0
}

/** 歌词页的二级页签：来源（播放器/当前播放/词源/同步）与下载 */
const LYRIC_TABS = [
  { k: 'source', label: '歌词来源' },
  { k: 'download', label: '歌词下载' },
] as const
const lyricTab = ref<(typeof LYRIC_TABS)[number]['k']>('source')

/**
 * 歌词来源里的三级页签。
 *
 * 「播放器 / 当前播放 / 搜索结果 / 时钟偏移」天天看，词源排序是一次性配置，
 * 分两层以后前者不用每次翻过一长串词源列表。
 */
const SRC_TABS = [
  { k: 'play', label: '播放与歌词' },
  { k: 'sources', label: '词源管理' },
  { k: 'exp', label: '实验性设置' },
] as const
const srcTab = ref<(typeof SRC_TABS)[number]['k']>('play')

/**
 * 歌词面板页的二级页签。
 *
 * 设置项已经四十多个，一列排下来得从头滚到尾。按"改什么"分成五类，
 * 每类都在一屏内：常规（显隐/锁定/位置）、文本（字与色）、布局（容器）、
 * 动效、歌词信息（开关 + 内容）。
 */
const LOOK_TABS = [
  { k: 'general', label: '常规' },
  { k: 'text', label: '文本' },
  { k: 'layout', label: '布局' },
  { k: 'motion', label: '动效' },
  { k: 'info', label: '歌词信息' },
  { k: 'media', label: '媒体控件' },
] as const
const lookTab = ref<(typeof LOOK_TABS)[number]['k']>('general')

/**
 * 任务栏歌词的二级页签：三个。
 *
 * 原来是 常规 / 文本 / 内容 / 避让 四个，其中"位置"和"对齐"分在两个页里，
 * 调的时候要来回切 —— 现在把跟"摆哪儿、占多宽、字怎么排"有关的全收到「位置」，
 * 「常规」只留真正属于常规的（屏幕、空闲隐藏、预览），其余归「文本」。
 */
const TRAY_TABS = [
  { k: 'general', label: '常规' },
  { k: 'place', label: '位置' },
  { k: 'look', label: '内容' },
] as const
const trayTab = ref<(typeof TRAY_TABS)[number]['k']>('general')

/** 固定摆放的三个段落（自动避让关掉时才可选） */
const TRAY_POS = [
  { k: 'left', label: '左' },
  { k: 'center', label: '中' },
  { k: 'right', label: '右' },
] as const

/** 滑动方向：上 = 新句从下面推上来 */
const TRAY_DIRS = [
  { k: 'up', label: '向上' },
  { k: 'down', label: '向下' },
  { k: 'left', label: '向左' },
  { k: 'right', label: '向右' },
] as const

const DIR_LABEL: Record<string, string> = { up: '向上', down: '向下', left: '向左', right: '向右' }

function labelOfPos(k: string): string {
  return k === 'left' ? '左' : k === 'right' ? '右' : '中'
}

/**
 * 总开关关掉时把二级页签收回「常规」：
 * 其它页签这时是禁用状态，停在被禁用的页上会只剩一片空白。
 */
watch(
  () => settings.board.on,
  (on) => {
    if (!on) lookTab.value = 'general'
  },
)
watch(
  () => settings.tray.on,
  (on) => {
    if (!on) trayTab.value = 'general'
  },
)

/** 字色/描边色的最终值（封面取色时现场算）—— 色块和禁用态都看它 */
const lc = lyricColors

/**
 * 结果框滚动：鼠标在框里停够 1 秒才把滚轮交给框内。
 *
 * 不做成"进框就接管"是因为这些框夹在很长的设置页里：用户从上往下翻页时
 * 鼠标扫过框，滚轮一被吃掉，页面就卡在那儿不动了 —— 比不滚还烦。
 * 反过来，想滚框就得把鼠标停一下，是明确的意图。
 *
 * 三种情况立刻把滚轮还回去（并重新计时）：
 * 1. 滚到框的顶/底 —— 继续滚应该是滚页面；
 * 2. 一次滚了很多（用户明显在翻页，不是逐行微调）；
 * 3. 指针离开框。
 */
const BOX_HOVER_MS = 1000
const BOX_BIG_DELTA = 120

const vBoxScroll = {
  mounted(el: HTMLElement) {
    let since = 0
    const enter = (): void => {
      since = performance.now()
    }
    const leave = (): void => {
      since = 0
    }
    /** 这次滚轮的位置是不是落在框里（框可能刚被重建，enter 没来得及触发） */
    const inside = (e: WheelEvent): boolean => {
      const r = el.getBoundingClientRect()
      return (
        e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom
      )
    }
    const wheel = (e: WheelEvent): void => {
      // 自动候选列表是随搜索结果重建的：光标一直停在框里时 `pointerenter`
      // 不会再触发，`since` 永远是 0 —— 表现就是"手动搜索能滚、自动搜索滚不动"。
      // 所以第一次在框里滚的时候补一次计时，从现在开始算停留。
      if (!since) {
        if (!inside(e)) return
        since = performance.now()
        e.preventDefault()
        return
      }
      if (performance.now() - since < BOX_HOVER_MS) return
      if (Math.abs(e.deltaY) > BOX_BIG_DELTA || Math.abs(e.deltaX) > 40) {
        since = performance.now()
        return
      }
      const top = el.scrollTop <= 0
      const bottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 1
      if ((e.deltaY > 0 && bottom) || (e.deltaY < 0 && top)) {
        since = performance.now()
        return
      }
      e.preventDefault()
      el.scrollTop += e.deltaY
    }
    el.addEventListener('pointerenter', enter)
    el.addEventListener('pointerleave', leave)
    el.addEventListener('wheel', wheel, { passive: false })
    ;(el as unknown as Record<string, unknown>).__boxScroll = { enter, leave, wheel }
  },
  unmounted(el: HTMLElement) {
    const h = (el as unknown as Record<string, { enter: () => void; leave: () => void; wheel: (e: WheelEvent) => void }>).__boxScroll
    if (!h) return
    el.removeEventListener('pointerenter', h.enter)
    el.removeEventListener('pointerleave', h.leave)
    el.removeEventListener('wheel', h.wheel)
  },
}

/** 字色跟着封面走 */
const coverColorOn = computed(() => settings.appearance.colorMode === 'cover')

/**
 * 切字色来源。切到封面取色时描边至少给 1px ——
 * 这套自动描边的意义就是"把同色的字从背景里拎出来"，宽度 0 等于没开。
 */
function setColorMode(m: 'fixed' | 'cover'): void {
  settings.appearance.colorMode = m
  if (m === 'cover' && settings.appearance.strokeWidth <= 0) {
    settings.appearance.strokeWidth = 1
  }
}

/** 打开「单独设置」时用全局值铺一份底，之后只改差异项 */
function togglePerApp(g: GameApp, on: boolean): void {
  g.useGlobal = !on
  // 已经改过就保留，不要每次开都重置成全局值
  if (on && !g.over) {
    const g0 = settings.game
    g.over = {
      autoLock: g0.autoLock,
      hideBg: g0.hideBg,
      disableMedia: g0.disableMedia,
      hideInfo: g0.hideInfo,
      hideCover: g0.hideCover,
      hideText: g0.hideText,
      pauseViz: g0.pauseViz,
      hideTray: g0.hideTray,
      opacityOn: g0.opacityOn,
      opacity: g0.opacity,
    }
  }
}

/** 手动重新识别一次任务栏空档 */
async function retryTray(): Promise<void> {
  if (!isTauri) {
    say('浏览器预览里没有任务栏窗口')
    return
  }
  const r = await trayReposition()
  if (!r || r.mode === 'hidden') say('任务栏上没有放得下的空位')
  else say(r.fallback ? '已按固定区域摆放（这次没读到图标位置）' : '已重新识别任务栏空位')
}

/**
 * 超长句怎么处理：缩小还是换行。
 * 两者互斥，界面上是一对二选一，同一个按钮不会同时亮。
 */
const overflowMode = computed(() => (settings.appearance.autoWrap ? 'wrap' : 'shrink'))

function setOverflow(mode: 'shrink' | 'wrap'): void {
  settings.appearance.autoWrap = mode === 'wrap'
  settings.appearance.autoFit = mode === 'shrink'
}

/* --------------------------------------------------------------- 预览 */

/**
 * 预览不放演示歌词 —— 只有真的拿到歌词时，才拿"当前这一句"来看效果。
 * 设置窗口自己也在跑播放器（同一个 SMTC 源、歌词走本地缓存），
 * 所以这里的时间轴和词板是同步的。
 *
 * 注意：词板在前奏/尾奏时会把"当前格"让空，但预览条只有 112px 高，
 * 让空会把这一句整个顶出去 —— 所以预览把时间夹在这一句之内，
 * 永远按"正在唱"的样子渲染。这里看的是排版，不是播放进度。
 */
/** 没在播放时预览用的示例文本：按当前样式排满三行，字体字号照样能看出来 */
const PREVIEW_TEXT = '这是一行示例文本'

/**
 * 任务栏歌词预览。
 *
 * 只画"这一条摆在任务栏上是什么样"：位置用 position 决定、宽度按最大宽度
 * 折算成预览条的百分比、字色/字号/对齐都照设置来 —— 这几项互相影响，
 * 光看数字判断不了（尤其"居中 + 最大宽度"和"右侧 + 加宽"）。
 */
const trayPrevSlot = computed(() => {
  const t = settings.tray
  // 1920 逻辑像素当参考屏宽：最大宽度占屏宽的比例，落到预览条上就是宽度比例
  const pct = Math.max(20, Math.min(94, Math.round((t.maxWidth / 1920) * 100)))
  // 带封面 / 歌名时这一条本来就要宽一些：按真实比例会有三分之一的地方被
  // 封面的方块和歌名占掉，歌词只剩零宽、看着像坏了。给个下限，宁可比例不准
  const floor = t.cover || t.showTitle || t.showArtist ? 46 : 20
  const shown = Math.max(pct, floor)
  const margin =
    t.position === 'left' ? '0 auto 0 0' : t.position === 'right' ? '0 0 0 auto' : '0 auto'
  return { width: `${shown}%`, margin }
})

/** `#aarrggbb`（Rust 那套）→ CSS 认的 rgba() */
function cssColor(hex: string): string {
  const t = hex.trim().replace('#', '')
  if (t.length === 8) {
    const a = parseInt(t.slice(0, 2), 16) / 255
    const r = parseInt(t.slice(2, 4), 16)
    const g = parseInt(t.slice(4, 6), 16)
    const b = parseInt(t.slice(6, 8), 16)
    return `rgba(${r}, ${g}, ${b}, ${a.toFixed(3)})`
  }
  return hex
}

const trayPrevStyle = computed(() => {
  const t = settings.tray
  return {
    fontFamily: `"${t.fontFamily}", "Microsoft YaHei UI", system-ui, sans-serif`,
    fontSize: `${t.fontSize}px`,
    fontWeight: String(t.fontWeight),
    // 封面取色时直接用真画出来的那个颜色（含提亮和间奏淡化），不然预览会偏暗
    color: t.colorMode === 'cover' ? cssColor(trayColor.value) : t.color,
    textAlign: t.align,
  }
})

const trayPrevText = computed(() => trayText.value || '这一句歌词会显示在这里')
/** 预览里的歌名 / 歌手：跟真实窗口一样，是独立的一块 */
const trayPrevInfo = computed(() =>
  [trayTitle.value, trayArtist.value].filter(Boolean).join('  ·  '),
)

const trayPrevHint = computed(() => {
  const t = settings.tray
  const where = t.autoAvoid ? `自动避让 · 偏${labelOfPos(t.position)}` : `固定${labelOfPos(t.position)}`
  const anim =
    t.anim === 'fade'
      ? '淡入'
      : t.anim === 'slide'
        ? `滑动（${DIR_LABEL[t.animDir]}）`
        : '无动画'
  return `宽度上限 ${t.maxWidth}px · ${where} · 文字${labelOfPos(t.align)} · ${anim}`
})

const trayPrevClock = computed(() => {
  const d = new Date()
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
})

const previewDoc = computed<{ lines: LyricLine[]; time: number } | null>(() => {
  const doc = runtime.doc
  const n = doc?.lines.length ?? 0
  if (!doc || !n) {
    const lines: LyricLine[] = [0, 1, 2].map((i) => ({
      start: i * 10_000,
      end: i * 10_000 + 8_000,
      text: PREVIEW_TEXT,
    }))
    // 时间落在中间那一行，三行里中间是"当前句"，上下两行是上下文
    return { lines, time: 11_000 }
  }
  const i = findLineIndex(doc.lines, runtime.time)
  // 预览要同时看到上下文：取一句当"当前句"，前后各带一行，共三行。
  // 首尾句没有邻居时往里收一格，保证永远有三行可看。
  let idx = i < 0 ? 0 : Math.min(i, n - 1)
  idx = Math.min(Math.max(idx, 1), Math.max(0, n - 2))
  const start = Math.max(0, Math.min(idx - 1, n - 3))
  const lines = doc.lines.slice(start, start + 3)
  const cur = doc.lines[idx]
  const lo = cur.start
  const hi = Math.max(lo, cur.end - 1)
  return { lines, time: Math.min(Math.max(runtime.time, lo), hi) }
})

/**
 * 预览的这三行里到底有没有译文。翻译开关开着但这首歌词没有译文时，
 * 预览不该空出译文那一行 —— 词板那边也是这么处理的（LyricStage 的 showTrans）。
 */
const previewHasTrans = computed(() =>
  (previewDoc.value?.lines ?? []).some((l) => (l.trans ?? '').trim() !== ''),
)

/**
 * 预览条高度跟着字号/行距走：要放下三行，不然第三行会被裁掉。
 * 预览只做排版参考，所以卡在 112~268px 之间，别让它把设置页挤没。
 */
const previewH = computed(() => {
  const ap = settings.appearance
  const unit = Math.max(ap.lineHeight, ap.fontSize * 1.25)
  const trans = settings.view.translation && previewHasTrans.value ? 1.5 : 1
  return Math.round(Math.min(268, Math.max(112, unit * trans * 3)))
})

let raf = 0
let last = 0
function tick(now: number) {
  const dt = last ? Math.min(64, now - last) : 16
  last = now
  clock.tick(dt)
  runtime.time = clock.read()
  raf = requestAnimationFrame(tick)
}

/**
 * 预览纸张跟着配色模板走：白字模板垫深色壁纸，黑字模板垫浅色壁纸。
 * 否则选了黑字，预览还压在深色底上，看着就是"一团看不见的字"。
 */
const previewPaper = computed(() => ({
  background:
    activePreset.value === 'dark'
      ? 'radial-gradient(680px 300px at 18% 0%, rgba(150,178,255,.55), transparent 62%),' +
        'radial-gradient(520px 260px at 88% 100%, rgba(255,196,180,.5), transparent 62%),' +
        'linear-gradient(150deg,#cfd8ef,#e6dcef 55%,#d7deec)'
      : 'radial-gradient(680px 300px at 18% 0%, rgba(96,124,246,.55), transparent 62%),' +
        'radial-gradient(520px 260px at 88% 100%, rgba(226,96,152,.4), transparent 62%),' +
        'linear-gradient(150deg,#1b2140,#2a2140 55%,#141a2c)',
}))

const previewGlass = computed(() => {
  const n = parseInt(settings.glass.tint.replace('#', '').padEnd(6, '0'), 16)
  const rgb = Number.isNaN(n)
    ? '20,20,26'
    : `${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}`
  return { background: `rgba(${rgb}, ${settings.glass.alpha})` }
})

const showTrans = computed(() => settings.view.translation && previewHasTrans.value)

/**
 * 词板高度能放几行。
 *
 * 和舞台里的算法对齐（`unitH` / `capacity`）：行高取「用户行距」与
 * 「字号 × 1.25」的较大者，翻译开着放大 1.5 倍，旋转样式再压紧一档。
 * 信息栏 46px、进度条 10px 要扣掉 —— 不扣的话估出来的行数总比实际多一行。
 */
const capacity = computed(() => {
  const a = settings.appearance
  // 信息栏 = 歌词信息的三项里有任何一个在，或者媒体控件有按钮（两者可以独立开）
  const i = settings.info
  const m = settings.media
  const infoHead = i.show && (i.coverOn || i.titleOn || i.artistOn) ? 46 : 0
  const mediaHead = m.show && (m.parts.prev || m.parts.toggle || m.parts.next) ? 46 : 0
  const head = Math.max(infoHead, mediaHead)
  const bar = m.show && m.parts.bar ? 10 : 0
  const lh = Math.max(1, a.lineHeight, a.fontSize * 1.25)
  const trans = showTrans.value ? 1.5 : 1
  const tight = settings.view.rotate ? (showTrans.value ? 0.86 : 0.78) : 1
  const unit = lh * trans * tight
  const usable = Math.max(0, settings.window.height - head - bar)
  return Math.max(1, Math.floor(usable / unit))
})

/** 按样式开关决定哪些排版选项才有意义 */
const show = computed(() => ({
  // 模糊/淡出在旋转样式下也能调：旋转只是把同一套参数放大着用
  // （基准值乘 blurStep/0.7、fadeStep/0.12），所以默认值仍然是现在这个样子
  blur: true,
  fade: true,
  ktvColor: settings.view.karaoke,
  card: settings.info.show,
}))

/**
 * 水平对齐的可选项。旋转样式要拿一侧当圆心，没有"居中"这种画法，
 * 所以开着旋转时只留左 / 右。
 */
const H_ALIGNS = computed(() => {
  const all = [
    { k: 'left', label: '左' },
    { k: 'center', label: '中' },
    { k: 'right', label: '右' },
  ] as const
  return settings.view.rotate ? all.filter((it) => it.k !== 'center') : [...all]
})

/** 打开旋转时把居中的对齐收边 —— 居中没有圆心，画出来是绕中心扭 */
function toggleRotate(v: boolean): void {
  settings.view.rotate = v
  if (v && settings.appearance.align === 'center') settings.appearance.align = 'left'
}

/* --------------------------------------------------------------- 行为 */

const autostart = reactive({ value: false, busy: false })

const trackLine = computed(() => {
  if (runtime.trackTitle) {
    return runtime.trackArtist
      ? `${runtime.trackTitle} — ${runtime.trackArtist}`
      : runtime.trackTitle
  }
  return '未检测到正在播放的媒体'
})

const lyricState = computed(() => {
  if (runtime.doc) return `${runtime.doc.lines.length} 行`
  if (runtime.loading) return '正在获取歌词…'
  return runtime.notice || '—'
})

/** 曲库名字统一一下写法：lrclib 是开放曲库的英文名，小写摆着有点突兀 */
const SOURCE_LABEL: Record<string, string> = { lrclib: 'LRCLIB' }

/** 歌词源（只做标记，不给链接 —— 曲库页面没有稳定可跳转的地址） */
const lyricSource = computed(() => {
  if (!runtime.doc) return ''
  const s = runtime.source || ''
  return s ? (SOURCE_LABEL[s] ?? s) : '未知来源'
})

/* ------------------------------------------------------------- 歌词源 */

/* 拖动排序：上面优先。拖的过程中只画指示线，松手才真正挪位置 */

/** 正在被拖动的词源下标；-1 = 没在拖 */
const dragFrom = ref(-1)
/** 将要插入的位置（插到第几行之前，取值 0..len）；-1 = 没在拖 */
const dropAt = ref(-1)

/** 指示线画在第几行之前。放回原位（等于当前下标或后一位）就不画 */
const dropLine = computed(() => {
  const from = dragFrom.value
  const to = dropAt.value
  if (from < 0 || to < 0) return -1
  if (to === from || to === from + 1) return -1
  return to
})

function onSrcPointerDown(e: PointerEvent, i: number): void {
  if (e.button !== 0 || runtime.searching) return
  // 开关和删除是"点"的，按下去不能开始拖
  if ((e.target as HTMLElement).closest('.tinyswitch, .rowdel')) return
  e.preventDefault()
  dragFrom.value = i
  dropAt.value = i
  document.body.classList.add('src-dragging')
  window.addEventListener('pointermove', onSrcPointerMove)
  window.addEventListener('pointerup', onSrcPointerUp)
  window.addEventListener('pointercancel', onSrcPointerUp)
}

function onSrcPointerMove(e: PointerEvent): void {
  if (dragFrom.value < 0) return
  // 指针下面是哪一行；落在行的一半以下就算插到它后面
  const el = (document.elementFromPoint(e.clientX, e.clientY) as HTMLElement | null)?.closest<HTMLElement>(
    '[data-src-row]',
  )
  if (!el) return
  const idx = Number(el.dataset.srcRow)
  const r = el.getBoundingClientRect()
  dropAt.value = e.clientY > r.top + r.height / 2 ? idx + 1 : idx
}

function onSrcPointerUp(): void {
  window.removeEventListener('pointermove', onSrcPointerMove)
  window.removeEventListener('pointerup', onSrcPointerUp)
  window.removeEventListener('pointercancel', onSrcPointerUp)
  document.body.classList.remove('src-dragging')
  const from = dragFrom.value
  const to = dropAt.value
  dragFrom.value = -1
  dropAt.value = -1
  if (from < 0 || to < 0) return
  const list = settings.lyric.sources
  // to 是"插到第 to 行之前"，元素取走后后面整体前移一位
  const target = Math.min(list.length - 1, Math.max(0, to > from ? to - 1 : to))
  if (target === from) return
  const [item] = list.splice(from, 1)
  list.splice(target, 0, item)
  commitSources()
}

/** 当前这首歌手选的是哪一条（按曲目从表里取，切回来还在） */
const currentPick = computed(() => pickOf(runtime.trackTitle, runtime.trackArtist))

/**
 * 候选里高亮哪一条：**只能有一条**，所以按下标算。
 *
 * 用户点过某条就以手选为准，否则用 Rust 标出来的 `chosen`。
 * 以前两个条件各自画一次，手选和 chosen 指向不同候选时（点了 A、Rust 那边
 * 这次装载还没回来，或装载失败）两行会同时亮；用 id 比也会撞 —— 同一个源
 * 返回两条同曲名同歌手的候选时 id 一模一样。按下标取第一条，绝不会亮两行。
 */
const selIndex = computed(() => {
  const list = candList.value
  if (currentPick.value) {
    const i = list.findIndex((c) => candidateId(c) === currentPick.value)
    if (i >= 0) return i
  }
  return list.findIndex((c) => c.chosen)
})

const board = ref<CandidateBoard | null>(null)

async function refreshBoard(): Promise<void> {
  if (!isTauri) return
  board.value = await lastCandidates()
}

/**
 * 换歌时把候选清单多拉几次。
 *
 * 平时靠 2 秒一次的轮询，但一次真正的搜索（三个源并发）要 1~3 秒，
 * 后台补全还要再等 450ms 才发起 —— 只拉 350 / 1400ms 这两下，补全的结果
 * 往往落在两次之间，界面就一直停在"只有缓存那一条"。所以按补全最慢的
 * 时间线多铺几拍。
 */
watch(
  () => runtime.trackTitle,
  (v, old) => {
    if (!v || v === old) return
    for (const ms of [350, 900, 1600, 2600, 4000, 6000]) {
      window.setTimeout(() => void refreshBoard(), ms)
    }
  },
)

/**
 * 同一个曲目身份比较稳一点：两边只差首尾空格/多空格/大小写时不该判成"另一首"。
 * 真按原串比，SMTC 偶尔多吐一个空格就永远卡在"正在换成…"。
 */
function sameTrackKey(a: string, b: string): boolean {
  const n = (s: string) => s.replace(/\s+/g, ' ').trim().toLowerCase()
  return n(a) === n(b)
}

/** 清单还是上一首歌的（刚切歌、搜索还没回来）。这时不能说"没有结果" */
const boardStale = computed(() => {
  const b = board.value
  // 后端在 `current` 里给了"读清单时正在播的那首"，以它为准；
  // 老版本后端没有这个字段时退回本窗口的 runtime 比对。
  if (b && b.current) return !sameTrackKey(b.track, b.current)
  return !!b && !sameTrackKey(b.track, `${runtime.trackTitle}\u0001${runtime.trackArtist}`)
})

/** 当前歌词由网易云增强原生提供：不走在线词源搜索，也不展示旧候选 */
const ncmNativeLyric = computed(
  () => runtime.ncmActive && runtime.source === '网易云增强',
)

/** 只显示当前这首歌的候选：Rust 那边切歌后会整份换掉清单 */
const candList = computed(() => {
  if (ncmNativeLyric.value) return []
  const b = board.value
  if (!b) return []
  const isCurrent = b.current
    ? sameTrackKey(b.track, b.current)
    : sameTrackKey(b.track, `${runtime.trackTitle}\u0001${runtime.trackArtist}`)
  if (!isCurrent) return []
  // 阈值早就由后端筛过了，这里只管排序和条数
  return b.items.slice().sort((a, b2) => b2.score - a.score).slice(0, 8)
})

/**
 * 词源列表的每次改动都走这里收尾：
 * 锁住搜索按钮、立刻落盘。词板和设置页的播放循环每拍比对词源签名，
 * 发现变了就自己重取这首。
 *
 * 手选表不动：它是按曲目记的，某个源被停用/删掉不代表这条记录就作废 ——
 * 真取不到时后端会退回自动打分，日志里留一行，用户重新点一条就覆盖掉了。
 */
function commitSources(): void {
  lockSearch()
  saveSettings()
}

function toggleSource(id: string, on: boolean): void {
  if (runtime.ncmActive) return
  const src = settings.lyric.sources.find((s) => s.id === id)
  if (!src) return
  src.enabled = on
  commitSources()
}

/** 本地词源和自定义词源能删；内置的三个一直留着，只允许停用 */
function removeSource(id: string): void {
  if (runtime.ncmActive) return
  const i = settings.lyric.sources.findIndex(
    (s) => s.id === id && (s.kind === 'local' || s.kind === 'custom'),
  )
  if (i < 0) return
  const [gone] = settings.lyric.sources.splice(i, 1)
  commitSources()
  say(`已删除词源：${gone.name}`)
}

/** 选一个文件夹加进词源。同一个路径不重复加 */
async function addLocalSource(): Promise<void> {
  if (runtime.ncmActive) return
  if (!isTauri) {
    say('浏览器预览里没有文件夹选择器')
    return
  }
  const path = await pickLyricFolder()
  if (!path) return
  if (settings.lyric.sources.some((s) => s.kind === 'local' && s.path === path)) {
    say('这个文件夹已经加过了')
    return
  }
  const name = path.split(/[\\/]/).filter(Boolean).pop() || '本地'
  settings.lyric.sources.push({
    id: `local:${Date.now()}`,
    kind: 'local',
    name,
    path,
    enabled: true,
  })
  commitSources()
  say(`已加入本地词源：${name}`)
}

/**
 * 点下去就先把按钮锁住。
 *
 * 取词是播放循环下一拍（250ms 后）才发起的，这段空窗足够连点好几下；
 * 而真正开始搜索后 player.ts 会接管这个标志（带 15 秒超时）。
 * 这里再挂一个 4 秒的兜底：万一那次请求因为 guard 没发出去，
 * 不能让按钮一直按不动。
 */
let pickLockTimer: number | null = null
function lockSearch(): void {
  runtime.searching = true
  if (pickLockTimer) clearTimeout(pickLockTimer)
  pickLockTimer = window.setTimeout(() => {
    pickLockTimer = null
    if (!runtime.loading) runtime.searching = false
  }, 4000)
}

/** 候选的稳定标识，与 Rust 侧 candidate_id 一致 */
function candidateId(c: LyricCandidate): string {
  return `${c.source_id}|${c.title}|${c.artist}`
}

/* ------------------------------------------------------------- 下载歌词 */

/** 「当前播放」/「手动搜索」 */
const dlMode = ref<'now' | 'manual'>('now')
const dlTitle = ref('')
const dlArtist = ref('')
const dlResults = ref<LyricCandidate[]>([])
const dlSearched = ref(false)
const dlBusy = ref(false)
/** 手动搜索只搜这一个词源（必选）：用户在下载页自己挑，不跟着全局优先级走 */
const dlSrc = ref('')
/** 可选的词源（沿用「歌词来源」里启用的那一批） */
const dlSrcItems = computed(() =>
  settings.lyric.sources.filter((s) => s.enabled).map((s) => ({ value: s.id, label: s.name })),
)
/** 下拉触发器上显示的文字 */
const dlSrcLabel = computed(() => {
  const hit = dlSrcItems.value.find((s) => s.value === dlSrc.value)
  return hit ? hit.label : '选择词源（必选）'
})

/** exe 同级的 `歌词` 文件夹，Rust 侧给绝对路径 */
const outDir = ref('')

/** 下载用的词源：和播放用同一套（已启用、按优先级） */
function dlSources(): LyricSourceSpec[] {
  return settings.lyric.sources
    .filter((s) => s.enabled)
    .map((s) => ({
      id: s.id,
      kind: s.kind,
      path: s.path ?? '',
      name: s.name,
      ...(s.custom ? { custom: s.custom } : {}),
    }))
}

/** 只保留用户在下载页选中的那一个词源 */
function oneSource(): LyricSourceSpec[] {
  return dlSources().filter((s) => s.id === dlSrc.value)
}

function shortName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() || path
}

async function loadOutDir(): Promise<void> {
  if (!isTauri) return
  outDir.value = await lyricOutDir()
}

async function openOutDir(): Promise<void> {
  if (!isTauri) {
    say('浏览器预览里没有资源管理器')
    return
  }
  if (!(await openLyricOutDir())) say('还没有下载过歌词，暂时没有歌词文件夹')
}

function setNameFmt(v: 'artist-title' | 'title-artist'): void {
  if (settings.download.nameFmt === v) return
  settings.download.nameFmt = v
  saveSettings()
}

/** 下完统一提示：成功报文件名（路径太长塞不下），失败报原因 */
function reportResult(r: { path?: string; error?: string }): void {
  if (r.path) say(`已下载：${shortName(r.path)}`)
  else say(`下载失败：${r.error || '未知原因'}`)
}

async function downloadNow(): Promise<void> {
  if (!runtime.trackTitle) {
    say('当前没有在播放的曲目')
    return
  }
  dlBusy.value = true
  try {
    reportResult(
      await downloadLyric({
        title: runtime.trackTitle,
        artist: runtime.trackArtist,
        duration: runtime.duration,
        sources: dlSources(),
        // 手动匹配中：下的是手动指定的那份；否则看自动候选里手选的是哪条
        id: currentMatch.value ? currentMatch.value.pick : currentPick.value,
        query: currentMatch.value
          ? { title: currentMatch.value.title, artist: currentMatch.value.artist }
          : null,
        nameFmt: settings.download.nameFmt,
      }),
    )
  } finally {
    dlBusy.value = false
  }
}

async function searchDownload(): Promise<void> {
  const t = dlTitle.value.trim()
  if (!t) {
    say('先填歌名')
    return
  }
  if (!dlSrc.value) {
    say('先选一个词源')
    return
  }
  dlBusy.value = true
  dlSearched.value = false
  try {
    dlResults.value = await searchLyrics(t, dlArtist.value.trim(), 0, oneSource())
    dlSearched.value = true
  } finally {
    dlBusy.value = false
  }
}

async function downloadItem(c: LyricCandidate): Promise<void> {
  dlBusy.value = true
  try {
    reportResult(
      await downloadLyric({
        title: dlTitle.value.trim(),
        artist: dlArtist.value.trim(),
        sources: oneSource(),
        id: candidateId(c),
        nameFmt: settings.download.nameFmt,
      }),
    )
  } finally {
    dlBusy.value = false
  }
}

/**
 * 点一条候选就用它，再点一次取消、回到自动打分。
 * 记住的是"这首歌 + 这一条"，切歌、重启之后照样生效。
 */
function pickCandidate(c: LyricCandidate): void {
  if (runtime.ncmActive) return
  if (!runtime.trackTitle) return
  const id = candidateId(c)
  setPick(runtime.trackTitle, runtime.trackArtist, currentPick.value === id ? '' : id)
  lockSearch()
  saveSettings()
}

/* ------------------------------------------------------- 手动匹配 */

/**
 * 手动匹配：自动匹配压根搜不出来的曲目（歌名/歌手本身就错），
 * 用户自己填一组关键词搜一次，点一条钉在这首歌上。
 *
 * 记录按曲目存（`settings.lyric.matches`），回到这首歌还用它；
 * 没有记录的曲目一律走自动匹配 —— 也就是"换到下一首自动恢复"。
 * `manualUi` 只是设置页这一刻的界面状态，不落盘，切歌就重算。
 */
const manualUi = ref(false)
const mTitle = ref('')
const mArtist = ref('')
const mResults = ref<LyricCandidate[]>([])
const mBusy = ref(false)
const mSearched = ref(false)
/** 这一批结果是按哪组关键词搜出来的 —— 应用时用它，避免"改了输入框但没重搜" */
const mUsed = ref({ title: '', artist: '' })

const currentMatch = computed(() => matchOf(runtime.trackTitle, runtime.trackArtist))

/** 切歌 / 有记录时的界面同步：有记录就是"手动"，没记录回到"自动" */
watch(
  () => trackKey(runtime.trackTitle, runtime.trackArtist),
  () => {
    mResults.value = []
    mSearched.value = false
    manualUi.value = !!currentMatch.value
    if (currentMatch.value) {
      mTitle.value = currentMatch.value.title
      mArtist.value = currentMatch.value.artist
    } else {
      void prefillTerms()
    }
  },
  { immediate: true },
)

/** 预填自动匹配实际会用的关键词（Rust 清洗后的），用户只改错的那部分 */
async function prefillTerms(): Promise<void> {
  if (!runtime.trackTitle) {
    mTitle.value = ''
    mArtist.value = ''
    return
  }
  if (!isTauri) {
    mTitle.value = runtime.trackTitle
    mArtist.value = runtime.trackArtist
    return
  }
  const q = await lyricTerms(runtime.trackTitle, runtime.trackArtist)
  mTitle.value = q.title
  mArtist.value = q.artist
}

/** 自动 / 手动：点回自动 = 删掉这首歌的手动记录，回到完全自动 */
function setMatchMode(m: 'auto' | 'manual'): void {
  if (runtime.ncmActive) return
  if (m === 'auto') {
    manualUi.value = false
    if (currentMatch.value && runtime.trackTitle) {
      setMatch(runtime.trackTitle, runtime.trackArtist, null)
      saveSettings()
    }
    return
  }
  manualUi.value = true
  mResults.value = []
  mSearched.value = false
  if (currentMatch.value) {
    mTitle.value = currentMatch.value.title
    mArtist.value = currentMatch.value.artist
  } else {
    void prefillTerms()
  }
}

async function searchManual(): Promise<void> {
  if (runtime.ncmActive) return
  const t = mTitle.value.trim()
  if (!t) {
    say('先填歌名')
    return
  }
  mBusy.value = true
  mSearched.value = false
  mUsed.value = { title: t, artist: mArtist.value.trim() }
  try {
    mResults.value = await searchLyrics(t, mArtist.value.trim(), 0, dlSources())
    mSearched.value = true
  } finally {
    mBusy.value = false
  }
}

/** 点一条结果：把"这首曲目 = 这组关键词 + 这条候选"钉下来 */
function applyMatch(c: LyricCandidate): void {
  if (runtime.ncmActive) return
  if (!runtime.trackTitle) {
    say('当前没有在播放的曲目')
    return
  }
  const t = mUsed.value.title || mTitle.value.trim()
  if (!t) return
  setMatch(runtime.trackTitle, runtime.trackArtist, {
    title: t,
    artist: mUsed.value.title ? mUsed.value.artist : mArtist.value.trim(),
    pick: candidateId(c),
  })
  saveSettings()
  say('已按这份歌词匹配')
}

function clearMatch(): void {
  if (!runtime.trackTitle) return
  setMatch(runtime.trackTitle, runtime.trackArtist, null)
  saveSettings()
  manualUi.value = false
}


function fmtTime(sec: number): string {
  const t = Math.max(0, Math.floor(sec))
  return `${Math.floor(t / 60)}:${String(t % 60).padStart(2, '0')}`
}

/** 带一位小数 —— 和下面的「时钟」用同一精度，两行才能直接对着看 */
function fmtTenth(sec: number): string {
  const t = Math.max(0, sec)
  const whole = Math.floor(t)
  const tenth = Math.floor((t - whole) * 10)
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, '0')}.${tenth}`
}

/** 直接把系统给的原始进度显示出来：进度不走时一眼能看出是播放器没给数 */
const progressText = computed(() => {
  if (!runtime.trackTitle) return '—'
  const pos = fmtTenth(runtime.rawPosition)
  if (!runtime.duration) return `${pos} · ${runtime.playing ? '播放中' : '已暂停'}`
  return `${pos} / ${fmtTime(runtime.duration)} · ${runtime.playing ? '播放中' : '已暂停'}`
})

/**
 * 歌词时钟读到的位置。它应该和上面「进度」几乎一致；
 * 若明显落后/超前，说明同步链路有问题，看一眼就能定位，不用再猜。
 */
const clockText = computed(() => {
  if (!runtime.trackTitle) return '—'
  return fmtTenth(runtime.time / 1000)
})

/* ----------------------------------------------------------- 配色模板 */

type PresetKey = 'light' | 'dark'

const PRESETS = {
  light: {
    colorCurrent: '#ffffff',
    colorOther: '#cfcfc8',
    colorHighlight: '#7fd4ff',
    strokeColor: '#0a0a0c',
    // 白字只留一圈细描边：够把字从浅色壁纸上拎出来，又不显得字变粗
    strokeWidth: 1.0,
    shadowColor: '#000000',
    shadow: 0.6,
  },
  dark: {
    colorCurrent: '#131317',
    colorOther: '#3a3a44',
    colorHighlight: '#1b5cff',
    // 黑字必须配白描边，否则深色壁纸上几乎不可读；1.0 会糊成一团，0.8 刚好
    strokeColor: '#ffffff',
    strokeWidth: 0.8,
    shadowColor: '#ffffff',
    shadow: 0.28,
  },
} as const

const activePreset = computed<PresetKey | ''>(() => {
  const cur = settings.appearance.colorCurrent.toLowerCase()
  if (cur === PRESETS.light.colorCurrent) return 'light'
  if (cur === PRESETS.dark.colorCurrent) return 'dark'
  return ''
})

function applyPreset(key: PresetKey): void {
  Object.assign(settings.appearance, PRESETS[key])
}

/* ------------------------------------------------------------- 取色器 */

/**
 * 颜色直接交给原生的 `<input type="color">`（色块就是输入框本身）。
 *
 * 以前用"藏在角落的 input + 按钮 click() 触发"，在 WebView2 里点不出来 ——
 * 隐藏的 color input 拿不到用户手势，系统调色板根本不弹。现在色块自己就是
 * input，点它等于点原生控件，反而更稳。
 */

async function toggleAutostart(v: boolean) {
  settings.behavior.autostart = v
  saveSettings()
  autostart.busy = true
  const res = isTauri ? await setAutostart(v) : true
  autostart.busy = false
  if (isTauri && res !== true) {
    autostart.value = !v
    settings.behavior.autostart = !v
  } else {
    autostart.value = v
  }
}

async function toggleAlwaysOnTop(v: boolean) {
  settings.behavior.alwaysOnTop = v
  saveSettings()
  void setAlwaysOnTop(v)
}

/* --------------------------------------------------------------- 播放器 */

/**
 * SMTC 里能读到播放信息的播放器列表。
 * 沙盒/浏览器预览里拿不到，此时只留「自动」一个选项。
 */
const players = ref<PlayerInfo[]>([])
let playerTimer: ReturnType<typeof setInterval> | null = null

async function refreshPlayers(): Promise<void> {
  if (!isTauri) return
  players.value = await listPlayers()
}

/** 当前歌词实际来自哪个播放器（读不到就直说） */
const playerLabel = computed(() => {
  if (runtime.trackApp) return settings.lyric.player ? `${runtime.trackApp}（已指定）` : runtime.trackApp
  return settings.lyric.player ? '该播放器当前没有在播' : '未检测到播放器'
})

function pickPlayer(id: string): void {
  settings.lyric.player = id
  saveSettings()
  void setPlayerPref(id)
}

/** 锁定后不再跟随"谁在播"：指定的播放器不在时词板就当作没有播放 */
function togglePin(v: boolean): void {
  settings.lyric.pinPlayer = v
  saveSettings()
  void setPlayerPin(v)
}

function toggleAudioProbe(v: boolean): void {
  settings.lyric.audioProbe = v
  saveSettings()
  void setAudioProbe(v)
}

function toggleTitleClean(v: boolean): void {
  settings.lyric.titleClean = v
  saveSettings()
  void setTitleClean(v)
}

/* ------------------------------------------------------------- 实验性设置 */

/** 每行默认收起；展开状态不写入设置文件 */
const expOpen = reactive({ clean: false, audio: false, custom: false, ncm: false })

const customSources = computed(() => settings.lyric.sources.filter((s) => s.kind === 'custom'))
const csOpen = ref(false)
const csEditingId = ref('')
const csForm = ref<{ name: string; config: CustomSourceConfig } | null>(null)

const CUSTOM_DOC_URL =
  'https://github.com/YuuLuoLuo/LyricsFloat/blob/main/docs/custom-lyric-source.md'

function openCustomAdd(): void {
  csEditingId.value = ''
  csForm.value = null
  csOpen.value = true
}

function openCustomEdit(s: LyricSource): void {
  if (!s.custom) return
  csEditingId.value = s.id
  csForm.value = { name: s.name, config: JSON.parse(JSON.stringify(s.custom)) }
  csOpen.value = true
}

function closeCustomForm(): void {
  csOpen.value = false
  csForm.value = null
  csEditingId.value = ''
}

function saveCustom(name: string, config: CustomSourceConfig): void {
  if (csEditingId.value) {
    const s = settings.lyric.sources.find((x) => x.id === csEditingId.value && x.kind === 'custom')
    if (s) {
      s.name = name
      s.custom = config
      commitSources()
      say(`已更新词源：${name}`)
    }
  } else {
    settings.lyric.sources.push({
      id: `custom:${Date.now()}`,
      kind: 'custom',
      name,
      custom: config,
      enabled: true,
    })
    commitSources()
    say(`已添加自定义词源：${name}`)
  }
  closeCustomForm()
}

function openCustomDoc(): void {
  if (isTauri) void openUrl(CUSTOM_DOC_URL)
  else window.open(CUSTOM_DOC_URL, '_blank')
}

const BETTERNCM_URL = 'https://github.com/std-microblock/chromatic/tree/v2?tab=readme-ov-file'
const NCM_PLUGIN_REPO_URL = 'https://github.com/YuuLuoLuo/LyricsFloat-ncm-plugin'

function openBetterNcm(): void {
  void openLink(BETTERNCM_URL)
}

function openNcmRepo(): void {
  void openLink(NCM_PLUGIN_REPO_URL)
}

/* ---------------------------------------------------- 网易云增强（实验性） */

const ncmStatusVal = ref<NcmStatus | null>(null)
const ncmBusy = ref(false)
const ncmModal = ref<'' | 'risk' | 'locate'>('')
const ncmCountdown = ref(0)
let ncmCdTimer: ReturnType<typeof setInterval> | null = null
let ncmPoll: ReturnType<typeof setInterval> | null = null

/** 设置里记为已安装，但插件目录/文件实际不在时视作未安装（可重新安装） */
const ncmInstalled = computed(
  () =>
    settings.lyric.ncmEnhance.installed &&
    (ncmStatusVal.value ? ncmStatusVal.value.file_exists : true),
)

/** 下载安装进行中的实时阶段（Rust 的 install_stage：下载中 / 校验中 / 安装中） */
const ncmStageText = computed(() => {
  const st = ncmStatusVal.value?.install_stage || ''
  if (st === 'downloading') return '下载中…'
  if (st === 'verifying') return '校验中…'
  if (st === 'installing') return '安装中…'
  return ncmBusy.value ? '准备中…' : ''
})

async function refreshNcm(): Promise<void> {
  if (!isTauri) return
  const s = await ncmStatus()
  if (s) ncmStatusVal.value = s
}

/** 联网查一次最新插件版本（Rust 侧 30 秒内不重复请求）；manual=true 为手动点检查更新，强制联网并提示结果 */
const ncmChecking = ref(false)
async function checkNcmUpdate(manual = false): Promise<void> {
  if (!isTauri) return
  if (manual) {
    if (ncmChecking.value) return
    ncmChecking.value = true
    try {
      const s = await ncmCheckUpdate(true)
      if (s) ncmStatusVal.value = s
      if (s?.plugin_update_available) {
        say(`发现插件新版本 ${s.plugin_latest_version || ''}`)
      } else if (s?.plugin_latest_version) {
        say(`插件已是最新版本（${s.plugin_latest_version}）`)
      } else {
        say('检查插件更新失败，请稍后重试')
      }
    } finally {
      ncmChecking.value = false
    }
    return
  }
  const s = await ncmCheckUpdate()
  if (s) ncmStatusVal.value = s
}

function toggleNcm(v: boolean): void {
  if (!ncmInstalled.value) return
  settings.lyric.ncmEnhance.enabled = v
  saveSettings()
  if (isTauri) void ncmConfigure(settings.lyric.ncmEnhance)
}

function clearNcmCd(): void {
  if (ncmCdTimer) {
    clearInterval(ncmCdTimer)
    ncmCdTimer = null
  }
}

function openNcmRisk(): void {
  clearNcmCd()
  ncmModal.value = 'risk'
  // 首次安装需等待 8 秒确认；已安装后的「重新安装」不再等待
  if (ncmInstalled.value) {
    ncmCountdown.value = 0
    return
  }
  ncmCountdown.value = 8
  ncmCdTimer = setInterval(() => {
    ncmCountdown.value -= 1
    if (ncmCountdown.value <= 0) clearNcmCd()
  }, 1000)
}

function openNcmLocate(): void {
  ncmModal.value = 'locate'
}

function closeNcmModal(): void {
  ncmModal.value = ''
  clearNcmCd()
}

function applyNcmInstall(r: {
  plugin_dir: string
  plugin_path: string
  plugin_version: string
  ncm_version: string
  bn_version: string
}): void {
  const n = settings.lyric.ncmEnhance
  n.installed = true
  n.pluginDir = r.plugin_dir
  n.pluginPath = r.plugin_path
  n.pluginVersion = r.plugin_version
  n.ncmVersion = r.ncm_version
  n.bnVersion = r.bn_version
  saveSettings()
  if (isTauri) void ncmConfigure(n)
  void refreshNcm()
}

async function confirmNcmInstall(): Promise<void> {
  closeNcmModal()
  if (ncmBusy.value) return
  ncmBusy.value = true
  // 安装期间加快轮询，让按钮上能及时显示 下载中 → 校验中 → 安装中
  const fast = window.setInterval(() => void refreshNcm(), 120)
  try {
    let r = await ncmInstallPlugin()
    // 只有自动没找到 BetterNCM 目录时才让用户手动选目录再下载一次；
    // 下载/校验失败不让选目录，直接提示（提示里带插件仓库地址，可手动下载安装）
    if (r && !r.ok && r.need_dir) {
      const dir = await ncmPickPluginDir()
      if (dir) r = await ncmInstallPlugin(dir)
    }
    if (r && r.ok) {
      applyNcmInstall(r)
      say(r.message || '已安装，重启网易云后生效')
    } else {
      say(r?.message || '安装失败')
    }
  } finally {
    window.clearInterval(fast)
    ncmBusy.value = false
    void refreshNcm()
  }
}

async function confirmNcmLocate(): Promise<void> {
  const p = settings.lyric.ncmEnhance.pluginPath || ncmStatusVal.value?.plugin_path || ''
  ncmModal.value = ''
  if (!p) {
    say('找不到插件位置，请重新安装')
    return
  }
  const ok = await ncmPluginLocation(p)
  if (!ok) say('打开资源管理器失败')
}

/** 导出单个自定义词源成一个 json 文件，方便单独分享（导入时仍直接识别） */
async function exportCustomOne(s: LyricSource): Promise<void> {
  if (!s.custom) return
  if (!isTauri) {
    say('浏览器预览里不能导出文件')
    return
  }
  const payload = {
    schema: 'lyricsfloat.custom-sources',
    version: 1,
    exportedAt: new Date().toISOString(),
    sources: [{ name: s.name, custom: s.custom }],
  }
  const safe = s.name.replace(/[\\/:*?"<>|]/g, ' ').trim() || '自定义词源'
  const p = await exportCustomSources(JSON.stringify(payload, null, 2), `LyricsFloat词源-${safe}.json`)
  if (p) say(`已导出「${s.name}」到 ${p}`)
}

/** 从 json 文件导入自定义词源：合并进现有列表，完全相同的跳过，不覆盖已有条目 */
async function importCustom(): Promise<void> {
  if (!isTauri) {
    say('浏览器预览里不能导入文件')
    return
  }
  const path = await pickCustomSourcesImport()
  if (!path) return
  const text = await settingsImportFile(path)
  if (!text) {
    say('导入失败：读不到文件或不是 json')
    return
  }
  let raw: unknown
  try {
    raw = JSON.parse(text)
  } catch {
    say('导入失败：文件不是合法 JSON')
    return
  }
  let items: unknown[] = []
  if (Array.isArray(raw)) {
    items = raw
  } else if (raw && typeof raw === 'object') {
    const o = raw as Record<string, unknown>
    if (Array.isArray(o.sources)) items = o.sources
    else if (o.custom || o.searchUrl) items = [o]
  }
  if (!items.length) {
    say('导入失败：文件里没有自定义词源')
    return
  }
  let added = 0
  let skipped = 0
  const base = Date.now()
  for (const it of items) {
    if (!it || typeof it !== 'object') {
      skipped++
      continue
    }
    const o = it as Record<string, unknown>
    const name = (typeof o.name === 'string' ? o.name.trim().slice(0, 60) : '') || '自定义'
    const custom = tameCustom(o.custom ?? o)
    if (!custom) {
      skipped++
      continue
    }
    const sig = JSON.stringify(custom)
    if (
      settings.lyric.sources.some(
        (s) => s.kind === 'custom' && s.name === name && JSON.stringify(s.custom) === sig,
      )
    ) {
      skipped++
      continue
    }
    let id = `custom:${base}-${added}`
    while (settings.lyric.sources.some((s) => s.id === id)) id += 'x'
    settings.lyric.sources.push({ id, kind: 'custom', name, custom, enabled: true })
    added++
  }
  if (added > 0) {
    commitSources()
    expOpen.custom = true
    say(
      skipped > 0
        ? `已导入 ${added} 个自定义词源（跳过 ${skipped} 个重复或无效）`
        : `已导入 ${added} 个自定义词源`,
    )
  } else {
    say(skipped > 0 ? '没有导入：条目都无效或已存在' : '没有可导入的词源')
  }
}

/** 锁定的播放器叫什么 —— 列表里没有（已退出）就退回系统给的 id */
const pinnedLabel = computed(() => {
  const id = settings.lyric.player
  if (!id) return '自动（未指定播放器）'
  return players.value.find((p) => p.id === id)?.name ?? id
})

/**
 * 「无播放时关闭词板」= 词板可能整个不在，尺寸/背景这些项就没意义了。
 *
 * 但只有"词板真的不在"时才该禁用：开关开着、此刻又有歌在放（哪怕没歌词，
 * 信息栏和控件还在），词板是在屏幕上的，调尺寸和背景当场就能看到效果。
 * 判据跟 App.vue 里 syncPark 停放词板用的是同一个：`hideWhenIdle && !runtime.trackTitle`。
 */
const parkMode = computed(() => settings.behavior.hideWhenIdle && !runtime.trackTitle)

function toggleHideWhenIdle(v: boolean) {
  settings.behavior.hideWhenIdle = v
  saveSettings()
}

/** 背景色预览：从封面取色时显示实际会用的那个颜色（没有封面是中灰） */
const autoTint = computed(() =>
  settings.glass.autoColor ? runtime.coverColor || '#808080' : settings.glass.tint,
)

/** 背景常显要同时告诉 Rust —— 窗口的可见性由它控制，光改 CSS 画不出来 */
function toggleGlassAlways(v: boolean): void {
  settings.glass.always = v
  saveSettings()
  void setGlassAlways(v)
}

/** 打开媒体控件时顺手把"文本居中"挪开：控件要贴在文本另一侧，居中没位置 */
function toggleMedia(v: boolean): void {
  settings.media.show = v
  if (v && settings.info.text === 'center') {
    settings.info.text = 'left'
  }
  saveSettings()
}

function setMediaMode(m: 'always' | 'hover'): void {
  // 切模式不动「锁定时可点击」的开关状态：悬停模式下它只是不生效，
  // 切回「一直显示」时用户之前的选择还在
  settings.media.mode = m
  saveSettings()
}

/**
 * 单独开关某个部件。四个全关等于控件没开，所以最后一个不许关。
 */
function togglePart(k: 'prev' | 'toggle' | 'next' | 'bar'): void {
  const p = settings.media.parts
  const on = Object.values(p).filter(Boolean).length
  if (p[k] && on <= 1) {
    say('至少要保留一个控件')
    return
  }
  p[k] = !p[k]
  saveSettings()
}

/* ------------------------------------------------- 歌词信息的三项开关 */

/** 封面 / 歌名 / 歌手，各自独立；三项都能关（那一段就不占位置了） */
const infoPartsNone = computed(
  () => !settings.info.coverOn && !settings.info.titleOn && !settings.info.artistOn,
)
/** 歌名和歌手只剩一项：那一行独占信息栏高度 */
const infoPartsSingle = computed(
  () => settings.info.titleOn !== settings.info.artistOn,
)
/** 歌词信息里有没有文字（媒体控件的位置项据此决定要不要出现） */
const infoTextOn = computed(
  () => settings.info.show && (settings.info.titleOn || settings.info.artistOn),
)

function toggleInfoPart(k: 'cover' | 'title' | 'artist'): void {
  if (k === 'cover') settings.info.coverOn = !settings.info.coverOn
  else if (k === 'title') settings.info.titleOn = !settings.info.titleOn
  else settings.info.artistOn = !settings.info.artistOn
  saveSettings()
}

/**
 * 隐藏延迟（歌词面板 / 任务栏歌词共用一个实现，见 `useNumDraft`）。
 * 单位都是秒，范围都是 1 秒 ~ 1 小时。
 */
const {
  draft: delayDraft,
  onInput: onDelayDraftInput,
  onChange: onPauseDelayInput,
} = useNumDraft({
  get: () => settings.behavior.pauseDelaySec,
  set: (v) => {
    settings.behavior.pauseDelaySec = v
    saveSettings()
  },
  min: 1,
  max: 3600,
})

const {
  draft: trayDelayDraft,
  onInput: onTrayDelayInput,
  onChange: onTrayDelayChange,
} = useNumDraft({
  get: () => settings.tray.pauseDelaySec,
  set: (v) => {
    settings.tray.pauseDelaySec = v
    saveSettings()
  },
  min: 1,
  max: 3600,
})

/** 悬停恢复的停留时长（秒）：0~30，可带小数；本地草稿避免轮询覆盖输入 */
const {
  draft: hoverSecDraft,
  onInput: onHoverSecInput,
  onChange: onHoverSecChange,
} = useNumDraft({
  get: () => settings.behavior.hideOnPauseHoverSec,
  set: (v) => {
    settings.behavior.hideOnPauseHoverSec = v
    saveSettings()
  },
  min: 0,
  max: 30,
})

function toggleDlSegmented(v: boolean): void {
  settings.update.segmented = v
  saveSettings()
}

/** 软件更新分段数：2~8 */
const {
  draft: dlSegDraft,
  onInput: onDlSegInput,
  onChange: onDlSegChange,
} = useNumDraft({
  get: () => settings.update.segments,
  set: (v) => {
    settings.update.segments = v
    saveSettings()
  },
  min: 2,
  max: 8,
})

async function doExportLog(): Promise<void> {
  if (!isTauri) {
    say('浏览器预览里没有日志')
    return
  }
  const path = await exportLog()
  say(path ? `已导出：${path}` : '导出失败，请重试')
}

/** 清掉本地歌词缓存：匹配错过的歌、想换源重试时用 */
async function doClearCache(): Promise<void> {
  if (!isTauri) {
    say('浏览器预览里没有缓存')
    return
  }
  const r = await clearLyricCache()
  if (!r) {
    say('清除失败，请重试')
    return
  }
  if (!r.files) {
    say('缓存已经是空的')
    return
  }
  const mb = (r.bytes / 1048576).toFixed(1)
  say(`已清除 ${r.files} 个歌词缓存（${mb} MB）`)
  void refreshCacheInfo()
}

/* --------------------------------------------------- 歌词缓存上限与占用 */

/** 缓存占用。只在打开设置页时问一次，之后改了上限或清了缓存才刷新 —— 不做实时轮询 */
const cacheInfo = ref<CacheInfo | null>(null)

async function refreshCacheInfo(): Promise<void> {
  if (!isTauri) return
  cacheInfo.value = await lyricCacheInfo()
}

/** 占用文案：`128 首 · 3.4 MB` */
const cacheUsage = computed(() => {
  const c = cacheInfo.value
  if (!c) return '—'
  const mb = c.bytes / 1048576
  const size = mb >= 10 ? `${mb.toFixed(0)} MB` : `${mb.toFixed(1)} MB`
  return `${c.files} 首 · ${size}`
})

/**
 * 改上限：落盘后立刻让后端按新上限收一次。
 * 收完把占用刷新一下，用户能直接看到"从 500 首压到 200 首"的结果。
 */
async function onCacheLimitInput(e: Event): Promise<void> {
  const el = e.target as HTMLInputElement
  const n = Math.max(0, Math.min(9999, Math.round(Number(el.value) || 0)))
  el.value = String(n)
  settings.lyric.cacheLimit = n
  trimTables()
  saveSettings()
  if (!isTauri) return
  cacheInfo.value = await lyricCachePrune(n)
}

function toggleLocked(v: boolean) {
  settings.behavior.locked = v
  saveSettings()
  void setLocked(v)
}

/** 词板被拖到屏幕外面时唯一的救回手段：挪回主屏顶部居中 */
function resetPos() {
  void resetBoardPosition()
}

/**
 * 关设置：直接隐藏。
 *
 * 试过"先淡出压小再隐藏"：WebView2 在透明窗口上对每一帧 opacity/transform
 * 都要重新合成，开和关都会闪；而且关的时候窗口还没真隐藏就又收到一次
 * `settings-shown`，动画从头播一遍 —— 看着就是"关不掉、又闪了一下"。
 * 回到最朴素的 show/hide。
 */
function close() {
  void closeSettingsWindow()
}

function quit() {
  void quitApp()
}

async function onTitleDown(e: PointerEvent) {
  if (e.button !== 0) return
  const el = e.target as HTMLElement
  if (el.closest('button')) return
  await startDragging(e)
}

/* --------------------------------------------------------- 配置导入导出 */

const dataPath = ref('')
const toast = ref('')
let toastTimer: ReturnType<typeof setTimeout> | null = null

function say(msg: string): void {
  toast.value = msg
  if (toastTimer) clearTimeout(toastTimer)
  toastTimer = setTimeout(() => {
    toast.value = ''
  }, 4200)
}

/** 在资源管理器里打开数据目录 */
function openDataFolder(): void {
  void openDataDir().then((ok) => {
    if (!ok) say('打不开数据文件夹')
  })
}

async function doExport(): Promise<void> {
  const p = await exportSettingsFile()
  // 空串 = 用户在另存为里取消了，不是失败，不用弹提示
  if (p) say(`已导出到 ${p}`)
}

/** 点「导入设置文件」：弹系统的打开对话框 */
async function doPickImport(): Promise<void> {
  const file = await settingsPickImport()
  if (!file) return
  await doImport(file)
}

async function doImport(file: string): Promise<void> {
  const ok = await importSettingsFile(file)
  if (ok) {
    saveSettings()
    say('设置已导入')
  } else {
    say('导入失败：不是有效的设置文件')
  }
}

let offDrop: (() => void) | null = null
let offUpdateProgress: (() => void) | null = null
let offSettingsShown: (() => void) | null = null

/* --------------------------------------------------------------- 关于 */

const version = ref('')
/** 开着详细日志时，日志区多一行提示用户复现后导出 */
const isLogBuild = ref(false)
const repoUrl = computed(() => (ABOUT.repo ? `https://github.com/${ABOUT.repo}` : ''))
/**
 * 两个版本号是不是同一版。GitHub 的 tag 带 v 前缀（v26.11_38），
 * exe 自报的是 26.11_38，直接比字符串会误判成"旧版"。
 */
function sameVersion(a: string, b: string): boolean {
  const norm = (s: string) => s.trim().replace(/^v/i, '').toLowerCase()
  return norm(a) !== '' && norm(a) === norm(b)
}

/** 网盘备用下载：GitHub 打不开时的去处（提取码在链接里） */
const PAN_URL = 'https://pan.quark.cn/s/a963666ed988?pwd=Gd1R'

interface UpdateState {
  kind: 'idle' | 'latest' | 'new' | 'error'
  text: string
  url?: string
  notes?: string
  /** Release 对应的版本号，用来判断这份日志是不是"当前这版"的 */
  version?: string
}

const updateState = ref<UpdateState>({ kind: 'idle', text: '' })
const checking = ref(false)

/**
 * 极简 Markdown 渲染 —— 只覆盖更新日志里会出现的几种：
 * 标题、无序列表、粗体、行内代码、分隔线。
 *
 * 不为它引第三方库：正文就十几行，为这点东西加一个几十 KB 的依赖不划算。
 * 先整体转义 HTML 再替换标记，Release 正文里夹带的标签不会被当成 DOM 执行。
 */
function renderNotes(md: string): string {
  const esc = (s: string) =>
    s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
  const inline = (s: string) =>
    esc(s)
      .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
      .replace(/`([^`]+)`/g, '<code>$1</code>')

  const html: string[] = []
  let list: string[] = []
  const flush = () => {
    if (!list.length) return
    html.push(`<ul>${list.map((x) => `<li>${x}</li>`).join('')}</ul>`)
    list = []
  }

  for (const raw of md.split(/\r?\n/)) {
    const t = raw.trim()
    // 空行和 --- 分隔线都不占版面
    if (!t || /^([-*_])\1{2,}$/.test(t)) {
      flush()
      continue
    }
    const head = /^(#{1,6})\s+(.*)$/.exec(t)
    if (head) {
      flush()
      html.push(`<h4>${inline(head[2])}</h4>`)
      continue
    }
    const item = /^[-*+]\s+(.*)$/.exec(t)
    if (item) {
      list.push(inline(item[1]))
      continue
    }
    flush()
    html.push(`<p>${inline(t)}</p>`)
  }
  flush()
  return html.join('')
}

const notesHtml = computed(() => renderNotes(updateState.value.notes || ''))

/** 日志标题：分清楚这份是"你要升到的新版"还是"你现在这版"的 */
const notesTitle = computed(() => {
  const s = updateState.value
  if (!s.notes) return ''
  if (s.kind === 'new') return `更新内容（${s.version}）`
  if (s.version && version.value && s.version === version.value) return '本次更新内容'
  return `发布版 ${s.version} 的更新内容`
})

async function doCheckUpdate(): Promise<void> {
  if (!ABOUT.repo) {
    say('仓库发布后才能检查更新')
    return
  }
  if (checking.value) return
  checking.value = true
  updateState.value = { kind: 'idle', text: '正在检查…' }

  const { info, error } = await checkUpdate(ABOUT.repo)
  checking.value = false

  if (error || !info) {
    updateState.value = { kind: 'error', text: error || '没有读到版本信息' }
    return
  }
  // 已是最新时也把日志带出来：用户点"检查更新"就是想看这次改了什么，
  // 只回一句"已是最新"等于什么都没说。
  updateState.value = {
    kind: info.newer ? 'new' : 'latest',
    text: info.newer
      ? `发现新版本 ${info.latest}${info.published ? ` · ${info.published}` : ''}`
      : `已是最新版本（${info.latest}）`,
    url: info.newer ? info.url : undefined,
    notes: info.notes,
    version: info.latest,
  }
  // 手上那份如果不是这次要装的版本（之前下了旧包），删掉，退回"下载更新"
  if (
    info.newer &&
    dlState.value === 'ready' &&
    dlVersion.value &&
    !sameVersion(dlVersion.value, info.latest)
  ) {
    await discardUpdate()
    dlState.value = 'idle'
    dlVersion.value = ''
    dlError.value = ''
  }
}

async function openLink(url: string): Promise<void> {
  if (!url) return
  if (isTauri) await openUrl(url)
  else window.open(url, '_blank')
}

/* ------------------------------------------- 通用页：更新通知（本体 + 插件） */

/** 通用页顶部置顶通知：本体有更新 / 网易云增强插件有更新；点「前往」跳对应页面 */
const genAppNewer = computed(() => updateState.value.kind === 'new')
const genPluginNewer = computed(() => !!ncmStatusVal.value?.plugin_update_available)
let genCheckedAt = 0

/** 打开设置时检查一次：本体 + 插件 */
async function checkGenUpdates(): Promise<void> {
  if (!isTauri) return
  // 10 秒内不重复联网查（设置刚打开时挂载与 settings-shown 可能挨着触发）
  if (Date.now() - genCheckedAt < 10_000) return
  genCheckedAt = Date.now()
  const p1 = (async () => {
    if (!ABOUT.repo) return
    await doCheckUpdate()
  })()
  const p2 = ncmCheckUpdate().then((s) => {
    if (s) ncmStatusVal.value = s
  })
  await Promise.all([p1, p2])
}

function gotoUpdate(which: 'app' | 'plugin'): void {
  if (which === 'app') {
    tab.value = 'about'
    return
  }
  tab.value = 'lyrics'
  lyricTab.value = 'source'
  srcTab.value = 'exp'
  expOpen.ncm = true
  // 等换页与展开动画开始后，把网易云增强这一行滚到视野中间
  window.setTimeout(() => {
    document
      .getElementById('exp-ncm')
      ?.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }, 200)
}

/* --------------------------------------------------------------- 下载更新 */

/**
 * idle → downloading → ready。
 * 「稍后重启」不做成按钮：关掉设置页不动就行，下次打开时 `update_ready`
 * 会把状态恢复成 ready，已下好的文件继续有效。
 */
const dlState = ref<'idle' | 'downloading' | 'canceling' | 'ready'>('idle')
/** 已下载那份的版本号，用来和"最新版"比对 */
const dlVersion = ref('')
const dlProgress = ref({ received: 0, total: 0, percent: 0 })
const dlError = ref('')

const dlText = computed(() => {
  if (dlState.value === 'canceling') return '正在取消…'
  const { received, total, percent } = dlProgress.value
  const mb = (n: number) => (n / 1048576).toFixed(1)
  if (!total) return `已下载 ${mb(received)} MB`
  return `${mb(received)} / ${mb(total)} MB（${percent}%）`
})

async function doDownloadUpdate(): Promise<void> {
  if (dlState.value === 'downloading' || dlState.value === 'canceling') return
  dlState.value = 'downloading'
  dlError.value = ''
  dlProgress.value = { received: 0, total: 0, percent: 0 }
  const expected = updateState.value.version ?? ''
  const segs = settings.update.segmented ? settings.update.segments : 1
  const r = await downloadUpdate(expected, segs)
  if (r.path) {
    dlState.value = 'ready'
    dlVersion.value = expected
  } else {
    dlState.value = 'idle'
    // 用户自己取消的不算失败；Rust 那边可能还没退出，别立刻放行第二次点击
    if (r.error && r.error !== '已取消') dlError.value = r.error
  }
}

/**
 * 取消只是给后台线程打个标记，真正停下要等它下一次读数据。
 * 所以这里先进「取消中」，等上面那个 await 回来再回到 idle ——
 * 否则用户点完取消马上再点下载，会撞上"正在下载中"。
 */
function doCancelDownload(): void {
  if (dlState.value !== 'downloading') return
  cancelUpdate()
  dlState.value = 'canceling'
  dlError.value = ''
}

async function doApplyUpdate(): Promise<void> {
  const r = await applyUpdate()
  // 成功的话进程马上就没了，这里只会拿到失败
  if (!r.error) return
  dlError.value = r.error
  // 文件被手动删了：Rust 已经把 READY 清空，界面也要退回"下载更新"
  if (r.error.includes('不见了')) {
    dlState.value = 'idle'
    dlVersion.value = ''
  }
}

/* --------------------------------------------------------------- 游戏模式 */

let procTimer: number | null = null

/** 置灰开关的气泡提示（fixed 定位，避免被滚动容器裁掉） */
const tip = ref<{ text: string; x: number; y: number; side: 'left' | 'below' } | null>(null)

function showTip(e: MouseEvent): void {
  const el = e.currentTarget as HTMLElement
  const text = el.dataset.tip
  if (!text) return
  const r = (el.querySelector('i') ?? el).getBoundingClientRect()
  // 开关都贴在右半边，气泡往左摆不会盖住别的行；太靠左才退化成放下方
  if (r.left > 280) {
    tip.value = {
      text,
      x: window.innerWidth - r.left + 10,
      y: r.top + r.height / 2,
      side: 'left',
    }
  } else {
    tip.value = { text, x: r.left, y: r.bottom + 8, side: 'below' }
  }
}

function hideTip(): void {
  tip.value = null
}

function samePath(a: string, b: string): boolean {
  return a.replace(/\//g, '\\').toLowerCase() === b.replace(/\//g, '\\').toLowerCase()
}

/**
 * 游戏模式里的「禁用媒体控件」有没有意义。
 * 控件挂在歌词信息栏上，信息栏关掉时控件本来就不显示，这项也就无从生效。
 */
const mediaLocked = computed(() => !settings.media.show)
const mediaLockTip = computed(() =>
  // 媒体控件现在是独立开关，不再依赖「显示歌词信息」
  settings.media.show ? '' : '「媒体控件」未开启，此设置不生效',
)

/** 下拉列表里的候选：当前有可见窗口的程序 */
const procs = ref<ForegroundInfo[]>([])

async function refreshProcs(): Promise<void> {
  if (!isTauri) return
  procs.value = await gameListProcesses()
}

/** 把一组程序加进标记列表（已存在的跳过） */
function addMarked(list: { path: string; name: string }[]): number {
  let added = 0
  for (const it of list) {
    if (settings.game.marked.some((g) => samePath(g.path, it.path))) continue
    settings.game.marked.push({ path: it.path, name: it.name, hide: false, useGlobal: true })
    added += 1
  }
  if (added) {
    saveSettings()
    pushGameMarked()
  }
  return added
}

/** 下拉列表的选项：程序名 + 窗口标题（同名进程靠标题区分） */
const procItems = computed(() =>
  procs.value.map((p) => ({ value: p.path, label: p.name, hint: p.title })),
)

/** 从下拉里选了一个程序 → 加入标记列表 */
function addProc(path: string): void {
  const hit = procs.value.find((p) => p.path === path)
  if (!hit) return
  say(addMarked([{ path: hit.path, name: hit.name }]) ? `已添加：${hit.name}` : '这个程序已经在列表里了')
}

/** 面板最底下「从文件选择…」：手动指定 exe */
async function browseExe(): Promise<void> {
  if (!isTauri) {
    say('浏览器预览里没有文件选择器')
    return
  }
  const path = await pickExePath()
  if (!path) return
  say(addMarked([{ path, name: shortName(path) }]) ? `已添加：${shortName(path)}` : '这个程序已经在列表里了')
}

/** 某个标记程序"关闭任务栏歌词"的生效值：没单独设置就继承全局 */
function trayHideOf(g: GameApp): boolean {
  const o = g.useGlobal ? undefined : g.over
  return o && o.hideTray !== undefined ? o.hideTray : settings.game.hideTray
}

function pushGameMarked(): void {
  if (!isTauri) return
  void gameSetMarked(
    settings.game.marked.map((g) => g.path),
    settings.game.marked.filter((g) => g.hide).map((g) => g.path),
    // Rust 只负责"这条路径要不要关任务栏歌词"，继承关系在前端算好
    settings.game.marked.filter((g) => trayHideOf(g)).map((g) => g.path),
  )
}

// 全局那套开关改了（比如关任务栏歌词），每个程序的生效值跟着变，得重推一次
watch(
  () => settings.game,
  () => pushGameMarked(),
  { deep: true },
)

function removeMarked(path: string): void {
  settings.game.marked = settings.game.marked.filter((g) => g.path !== path)
  saveSettings()
  pushGameMarked()
}

function toggleHide(g: { path: string; hide: boolean }, on: boolean): void {
  g.hide = on
  saveSettings()
  pushGameMarked()
}

/* --------------------------------------------------------------- 持久化 */

let saveTimer: ReturnType<typeof setTimeout> | null = null

// 时间偏移改了：通知后端重建歌词文档（预览与词板共用同一份）
watch(
  () => settings.lyric.offsetMs,
  () => reapplyOffset(),
)

// 词源 / 标题清洗 / 手动匹配表变化 → 推给后端歌词引擎（词板被挂起时也立即生效）
let engineCfgTimer: ReturnType<typeof setTimeout> | null = null
function scheduleEngineConfig(): void {
  if (engineCfgTimer) clearTimeout(engineCfgTimer)
  engineCfgTimer = setTimeout(() => pushEngineConfig(), 120)
}
watch(
  () => [settings.lyric.sources, settings.lyric.titleClean, settings.lyric.picks, settings.lyric.matches],
  scheduleEngineConfig,
  { deep: true },
)

// 任务栏样式 / 展示开关变化：设置页直接下发（词板 WebView 可能被挂起/遮挡）
let trayCfgTimer: ReturnType<typeof setTimeout> | null = null
watch(
  () => settings.tray,
  () => {
    if (!isTauri) return
    if (trayCfgTimer) clearTimeout(trayCfgTimer)
    trayCfgTimer = setTimeout(() => void trayApply(trayCfgNow()), 200)
  },
  { deep: true },
)
watch(
  () => settings.behavior.hideWhenIdle,
  (v) => {
    if (isTauri) void boardHideIdleChanged(v)
  },
)

/**
 * 调宽高时让词板临时显形。
 *
 * 词板静止态是全透明的（只剩字），改尺寸的时候完全看不出面板边界，
 * 只能等松手把鼠标移上去才知道改成了什么样。所以拖动滑块期间
 * 让它按"悬停"的样子亮起来，停手 1.4 秒后自动收起。
 */
const PEEK_MS = 1400
watch(
  () => [settings.window.width, settings.window.height],
  () => {
    if (isTauri) void peekBoard(PEEK_MS)
  },
)

// 播放器列表只在「歌词」页可见时轮询，别的页面不白烧定时器
watch(
  tab,
  (v) => {
    hideTip()
    if (playerTimer) {
      clearInterval(playerTimer)
      playerTimer = null
    }
    if (procTimer) {
      clearInterval(procTimer)
      procTimer = null
    }
    if (v === 'game') {
      void refreshProcs()
      procTimer = window.setInterval(() => void refreshProcs(), 3000)
    }
    if (v !== 'lyrics') return
    void refreshPlayers()
    void refreshBoard()
    playerTimer = setInterval(() => {
      void refreshPlayers()
      void refreshBoard()
    }, 2000)
  },
  { immediate: true },
)

watch(
  settings,
  () => {
    if (saveTimer) clearTimeout(saveTimer)
    saveTimer = setTimeout(() => saveSettings(), 90)
  },
  { deep: true },
)

/**
 * 两个总开关直接落地，等不及跨窗口同步。
 *
 * 词板窗口被全屏程序盖住时，WebView2 会把它的定时器降频/挂起 ——
 * 那边 900ms 一次的 pullSettings 可能十几秒都不跑，表现就是
 * 「开关已经关了，歌词还在画、任务栏还挂着」。
 */
watch(
  () => settings.board.on,
  (on) => {
    if (isTauri) void applyBoardOn(on)
  },
)
watch(
  () => settings.tray.on,
  (on) => {
    if (isTauri) void applyTrayOn(on)
  },
)

let stopPlayer: (() => void) | null = null
let stopGlide: (() => void) | null = null
let offToggles: (() => void) | null = null
let stopSeason: (() => void) | null = null
let syncTimer: ReturnType<typeof setInterval> | null = null
let onStorage: (() => void) | null = null

onMounted(async () => {
  raf = requestAnimationFrame(tick)
  // 页签高亮块滑动（导航 / 分段页签 / 三级文字页签 / 单选 chips）
  stopGlide = installGlide(document.querySelector('.win') ?? document.body)
  // 新年彩蛋：跨年窗口内切换设置页主题色并显示置顶祝福
  stopSeason = startSeasonPolling()
  if (isTauri) {
    const v = await getAutostart()
    if (typeof v === 'boolean') autostart.value = v
    version.value = (await appVersion()) || ''
    isLogBuild.value = await logBuild()
  } else {
    autostart.value = settings.behavior.autostart
  }

  // 输出目录在页面打开时取一次就够（exe 位置不会中途变）
  void loadOutDir()
  // 缓存占用同理：开页面量一次，之后只在改上限/清缓存时刷
  void refreshCacheInfo()

  // 上次已经下好更新、但没重启就关了设置：恢复成"立即重启"
  offUpdateProgress = await listenUpdateProgress((p) => {
    dlProgress.value = p
  })
  // 每次从托盘/词板打开设置，检查一次本体与插件更新
  offSettingsShown = await listenSettingsShown(() => {
    void checkGenUpdates()
  })
  // 上次已经下好、但没重启：恢复成"立即重启"（Rust 侧也会把版本号一起给回来）
  const ready = isTauri ? await updateReady() : null
  if (ready) {
    dlState.value = 'ready'
    dlVersion.value = ready.version
  }
  pushGameMarked()

  // 设置窗口自己接一路播放器（SMTC + 本地歌词缓存）：
  // 预览要显示"当前这一句"，就不能再拿演示歌词凑数。
  stopPlayer = await initPlayer()

  // 词板那边也可能改设置（托盘切换锁定），保持两边一致
  onStorage = () => pullSettings()
  window.addEventListener('storage', onStorage)
  syncTimer = setInterval(pullSettings, 900)

  // 播放来源偏好推给 Rust（词板窗口也会推，两边都推才不会互相覆盖）
  await setPlayerPref(settings.lyric.player)
  await setPlayerPin(settings.lyric.pinPlayer)
  await setAudioProbe(settings.lyric.audioProbe)
  await setTitleClean(settings.lyric.titleClean)
  await setGlassAlways(settings.glass.always)
  await refreshPlayers()

  // 设置文件 + 系统字体列表
  await initSettingsFile()
  if (isTauri) {
    void ncmConfigure(settings.lyric.ncmEnhance)
    void refreshNcm()
    ncmPoll = setInterval(() => void refreshNcm(), 1000)
    // 挂载时设置窗已经可见（例如刚更新完自动打开）：也检查一次；隐藏启动则等打开时的事件
    if (await settingsWindowVisible()) void checkGenUpdates()
  }
  dataPath.value = (await dataDir()) || ''
  const list = await listFonts()
  if (list && list.length) {
    const merged = new Set<string>(list)
    // 当前选中的字体即使系统没报出来也别让它从列表里消失
    merged.add(settings.appearance.fontFamily)
    fonts.value = [...merged].sort((a, b) => a.localeCompare(b, 'zh-Hans-CN'))
  }

  // 词板可能被挂起：设置页自己把取词配置/任务栏样式/空闲挂起开关同步给 Rust
  if (isTauri) {
    pushEngineConfig()
    void trayApply(trayCfgNow())
    await boardHideIdleChanged(settings.behavior.hideWhenIdle)
    const tg = await togglesGet()
    if (tg) {
      if (settings.board.on !== tg[0] || settings.tray.on !== tg[1]) {
        settings.board.on = tg[0]
        settings.tray.on = tg[1]
        saveSettings()
      }
    }
    offToggles = await listenTogglesChanged((b, t) => {
      settings.board.on = b
      settings.tray.on = t
      saveSettings()
    })
  }

  // 挂载完成、首帧马上上屏：让 Rust 收起更新时的等待小窗
  splashDone()

  // 拖一个 json 进来就能导入
  offDrop = await onFileDrop((paths) => {
    const f = paths.find((p) => p.toLowerCase().endsWith('.json'))
    if (!f) {
      say('请拖入 .json 设置文件')
      return
    }
    void doImport(f)
  })
})

onBeforeUnmount(() => {
  clearNcmCd()
  stopSeason?.()
  if (ncmPoll) clearInterval(ncmPoll)
  offUpdateProgress?.()
  offSettingsShown?.()
  if (procTimer) clearInterval(procTimer)
  cancelAnimationFrame(raf)
  if (saveTimer) clearTimeout(saveTimer)
  if (syncTimer) clearInterval(syncTimer)
  if (toastTimer) clearTimeout(toastTimer)
  if (engineCfgTimer) clearTimeout(engineCfgTimer)
  if (trayCfgTimer) clearTimeout(trayCfgTimer)
  stopPlayer?.()
  stopGlide?.()
  offToggles?.()
  offDrop?.()
  if (playerTimer) clearInterval(playerTimer)
  if (onStorage) window.removeEventListener('storage', onStorage)
  saveSettings()
})
</script>

<template>
  <div class="win" :class="{ 'season-newyear': season.active }">
    <header class="titlebar" @pointerdown="onTitleDown" @dblclick="minimizeSelf">
      <div class="brand">
        <img src="/icon.svg" alt="" class="logo" />
        <span>LyricsFloat 设置</span>
      </div>
      <div class="wctl">
        <button title="最小化" @click.stop="minimizeSelf">
          <svg viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.7" fill="none">
            <path d="M6 12h12" />
          </svg>
        </button>
        <button class="close" title="关闭" @click.stop="close">
          <svg viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.7" fill="none">
            <path d="M6.5 6.5l11 11M17.5 6.5l-11 11" />
          </svg>
        </button>
      </div>
    </header>
    <div class="main">
      <nav class="nav">
        <button
          v-for="t in TABS"
          :key="t.id"
          :class="{ on: tab === t.id }"
          @click="tab = t.id"
        >
          {{ t.label }}
          <em v-if="t.id === 'game' || t.id === 'tray'" class="betatag">BETA</em>
        </button>
        <div class="nav-spacer"></div>
        <div class="now" :title="trackLine">
          <div class="dot" :class="{ live: runtime.playing }"></div>
          <div class="now-text">{{ trackLine }}</div>
        </div>
      </nav>

      <div class="body">
        <!-- 预览只在要调样式的页面出现：其它页没有样式可调，占着位置反而干扰 -->
        <transition name="prev">
          <div
            v-if="tab === 'look' && settings.board.on"
            class="preview"
            :style="{ '--ph': `${previewH + 30}px` }"
          >
            <div class="paper" :style="[previewPaper, { height: `${previewH}px` }]">
              <div class="glasslayer" :style="previewGlass"></div>
              <LyricStage
                v-if="previewDoc"
                :lines="previewDoc.lines"
                :time="previewDoc.time"
                :height="previewH"
              />
              <div v-else class="paper-empty">{{ runtime.notice || '等待播放器' }}</div>
            </div>
          </div>
        </transition>

        <!-- 任务栏歌词：把"这一条摆在任务栏上是什么样"直接画出来。
             设置项里"位置 / 宽度 / 对齐"三个是互相影响的，光看数字猜不出来。 -->
        <transition name="prev">
          <div
            v-if="tab === 'tray' && settings.tray.on"
            class="preview tbpv"
            :style="{ '--ph': '110px' }"
          >
            <div class="tbprev">
              <span class="tbico"></span>
              <span class="tbico"></span>
              <div
                class="tbslot"
                :class="{ dbg: settings.tray.debug }"
                :style="trayPrevSlot"
              >
                <span v-if="settings.tray.cover" class="tbcover"></span>
                <span v-if="trayPrevInfo" class="tbinfo">{{ trayPrevInfo }}</span>
                <span class="tbtext" :style="trayPrevStyle">{{ trayPrevText }}</span>
              </div>
              <span class="tbico"></span>
              <span class="tbclock">{{ trayPrevClock }}</span>
            </div>
            <p class="tbprev-hint">{{ trayPrevHint }}</p>
          </div>
        </transition>

        <div ref="scrollEl" class="scroll">
          <!-- 一级页签跟二级页签用同一套过渡：换页是淡出淡入 + 轻微位移 -->
          <transition name="lk" mode="out-in" @before-enter="onPaneEnter">
            <div :key="tab" class="pgpane" :class="{ 'pg-ready': pgReady }">
            <!-- ---------------------------------------------------- 常规 -->
            <section v-show="tab === 'general'">
              <!-- 置顶通知：新年彩蛋 / 本体或插件有更新；有新版本时和新年祝福各占一行 -->
              <div v-if="season.active || genAppNewer || genPluginNewer" class="upd-sticky">
                <div v-if="season.active" class="ncm-takeover-tip upd-banner season-upd">
                  <span>LyricsFloat 祝您 {{ season.year }} 新年快乐<template v-if="season.subtitle"> · {{ season.subtitle }}</template></span>
                </div>
                <div v-if="genAppNewer" class="ncm-takeover-tip upd-banner">
                  <span>LyricsFloat 有新版本 {{ updateState.version || '' }} 可用</span>
                  <button type="button" class="linkbtn" @click="gotoUpdate('app')">前往</button>
                </div>
                <div v-if="genPluginNewer" class="ncm-takeover-tip upd-banner">
                  <span>
                    网易云增强插件有新版本 {{ ncmStatusVal?.plugin_latest_version || '' }} 可用
                  </span>
                  <button type="button" class="linkbtn" @click="gotoUpdate('plugin')">前往</button>
                </div>
              </div>
              <h3>启动</h3>
              <div class="row">
                <span class="lbl">开机自动启动</span>
                <div class="grow"></div>
                <label class="switch">
                  <input
                    type="checkbox"
                    :checked="autostart.value"
                    :disabled="autostart.busy"
                    @change="toggleAutostart(($event.target as HTMLInputElement).checked)"
                  />
                  <i></i>
                </label>
              </div>

              <h3>下载设置</h3>
              <div class="row">
                <span class="lbl">分段下载</span>
                <div class="grow muted">多连接同时下载；关闭后单连接，仍可断点续传</div>
                <label class="switch">
                  <input
                    type="checkbox"
                    :checked="settings.update.segmented"
                    @change="toggleDlSegmented(($event.target as HTMLInputElement).checked)"
                  />
                  <i></i>
                </label>
              </div>
              <div class="row" :class="{ faded: !settings.update.segmented }">
                <span class="lbl">分段数</span>
                <input
                  class="num"
                  type="number"
                  min="2"
                  max="8"
                  :value="dlSegDraft"
                  :disabled="!settings.update.segmented"
                  @input="onDlSegInput"
                  @change="onDlSegChange"
                />
                <span class="val unit">段</span>
              </div>
              <p class="hint">
                分段数可选 2~8。下载中断或关闭软件后再次下载会从已下载处继续；校验失败时自动删除并重新下载。
              </p>

              <h3>数据与缓存</h3>
              <div class="row">
                <span class="lbl">数据文件夹</span>
                <div class="grow path mono" :title="dataPath">
                  {{ dataPath || '（浏览器预览无目录）' }}
                </div>
                <button class="mini" @click="openDataFolder">打开</button>
              </div>
              <div class="danger-zone">
                <button class="ghost" @click="doExport">导出设置文件</button>
                <button class="ghost" @click="doPickImport">导入设置文件</button>
                <button class="ghost" @click="resetSettings">恢复默认</button>
              </div>

              <h3>歌词缓存</h3>
              <div class="row">
                <span class="lbl">缓存上限</span>
                <input
                  class="num"
                  type="number"
                  min="0"
                  max="9999"
                  :value="settings.lyric.cacheLimit"
                  @change="onCacheLimitInput"
                />
                <span class="val unit">首</span>
              </div>
              <div class="row">
                <span class="lbl">当前占用</span>
                <div class="grow muted">{{ cacheUsage }}</div>
                <span class="val"></span>
              </div>
              <p class="hint">上限填 0 表示不限制，超出时先删最久没用过的那几首。缓存占用非实时更新。</p>
              <div class="danger-zone">
                <button class="ghost" @click="doClearCache">清除歌词缓存</button>
              </div>

              <h3>日志</h3>
              <p class="hint">
                导出到软件所在目录，内容含版本、系统、窗口与设置、播放器与歌词匹配过程、异常记录。
              </p>
              <p v-if="isLogBuild" class="hint">
                日志含播放同步的细节。歌词快慢对不上时，复现后点下面「导出日志」，把文件发过来就能定位。
              </p>
              <div class="danger-zone">
                <button class="ghost" @click="doExportLog">导出日志</button>
              </div>

              <!-- 退出单独放在最底下，和"恢复默认"这类不退出进程的按钮分开 -->
              <div class="quitrow">
                <button class="danger" @click="quit">退出 LyricsFloat</button>
              </div>
            </section>

            <!-- ---------------------------------------------------- 歌词 -->
            <section v-show="tab === 'lyrics'">
              <div class="seg subtabs">
                <button
                  v-for="t in LYRIC_TABS"
                  :key="t.k"
                  :class="{ on: lyricTab === t.k }"
                  @click="lyricTab = t.k"
                >
                  {{ t.label }}
                </button>
              </div>

              <transition name="lk" mode="out-in">
                <div :key="lyricTab" class="lkpane">
                  <template v-if="lyricTab === 'source'">
                  <!-- 三级页签：播放与歌词（日常看的）/ 词源管理（配一次就完） -->
                  <div class="chips lv3">
                    <button
                      v-for="t in SRC_TABS"
                      :key="t.k"
                      class="chip"
                      :class="{ on: srcTab === t.k }"
                      @click="srcTab = t.k"
                    >
                      {{ t.label }}
                    </button>
                  </div>

                  <template v-if="srcTab === 'play'">
                  <p v-if="runtime.ncmActive" class="ncm-takeover-tip">
                    由网易云增强接管：播放进度、歌词与匹配使用网易云原生数据，部分来源/匹配设置暂不可改。
                  </p>
                  <h3>播放器</h3>
                  <div class="row">
                    <span class="lbl">当前播放器</span>
                    <div class="grow muted">{{ playerLabel }}</div>
                  </div>
                  <div class="row">
                    <span class="lbl">播放来源</span>
                    <div class="chips grow" :class="{ off: settings.lyric.pinPlayer }">
                      <button
                        class="chip"
                        :class="{ on: !settings.lyric.player }"
                        :disabled="settings.lyric.pinPlayer"
                        @click="pickPlayer('')"
                      >
                        自动
                      </button>
                      <button
                        v-for="p in players"
                        :key="p.id"
                        class="chip"
                        :class="{ on: settings.lyric.player === p.id }"
                        :title="p.id"
                        :disabled="settings.lyric.pinPlayer"
                        @click="pickPlayer(p.id)"
                      >
                        {{ p.name }}
                        <span v-if="p.playing" class="chip-dot"></span>
                      </button>
                    </div>
                  </div>
                  <p v-if="!players.length" class="hint">还没有读到播放器</p>
                  <div class="swrow single">
                    <label class="switch">
                      <span>锁定已选择的播放器</span>
                      <input
                        type="checkbox"
                        :checked="settings.lyric.pinPlayer"
                        @change="togglePin(($event.target as HTMLInputElement).checked)"
                      />
                      <i></i>
                    </label>
                  </div>
                  <p v-if="settings.lyric.pinPlayer" class="hint">当前已锁定：{{ pinnedLabel }}</p>

                  <h3>当前播放</h3>
                  <div class="row">
                    <span class="lbl">曲目</span>
                    <div class="grow muted">{{ trackLine }}</div>
                  </div>
                  <div class="row">
                    <span class="lbl">歌词</span>
                    <div class="grow muted">{{ lyricState }}</div>
                  </div>
                  <div class="row">
                    <span class="lbl">进度</span>
                    <div class="grow muted mono">{{ progressText }}</div>
                  </div>
                  <div class="row">
                    <span class="lbl">时钟</span>
                    <div class="grow muted mono">{{ clockText }}</div>
                  </div>

                  <div class="row">
                    <span class="lbl">歌词源</span>
                    <div class="grow">
                      <span v-if="currentMatch" class="srcbadge">手动匹配</span>
                      <span v-if="lyricSource" class="srcbadge">{{ lyricSource }}</span>
                      <span v-else-if="runtime.loading" class="muted">正在获取…</span>
                      <span v-else class="muted">{{ runtime.notice || '无可用歌词' }}</span>
                    </div>
                  </div>

                  <h3>搜索结果</h3>

                  <!-- 匹配方式：自动 = 现有的打分匹配；手动 = 自己填关键词搜一次 -->
                  <div class="row">
                    <span class="lbl">匹配方式</span>
                    <div class="seg grow">
                      <button :class="{ on: !manualUi }" :disabled="runtime.ncmActive" @click="setMatchMode('auto')">自动</button>
                      <button :class="{ on: manualUi }" :disabled="runtime.ncmActive" @click="setMatchMode('manual')">手动</button>
                    </div>
                    <span class="val"></span>
                  </div>

                  <!-- 自动 / 手动两块：高度用 AutoH 过渡，离场块脱离流，下面不会跳 -->
                  <AutoH>
                  <transition name="sw">
                  <!-- ------- 手动：搜索框 + 结果 ------- -->
                  <div v-if="manualUi" key="manual">
                    <div class="row">
                      <span class="lbl">歌名</span>
                      <input
                        v-model="mTitle"
                        class="txt grow"
                        type="text"
                        placeholder="要搜的歌名"
                        @keyup.enter="searchManual"
                      />
                      <span class="val"></span>
                    </div>
                    <div class="row">
                      <span class="lbl">歌手</span>
                      <input
                        v-model="mArtist"
                        class="txt grow"
                        type="text"
                        placeholder="歌手（可留空）"
                        @keyup.enter="searchManual"
                      />
                      <span class="val"></span>
                    </div>
                    <div class="row srcadd">
                      <button class="mini" :disabled="mBusy || runtime.ncmActive" @click="searchManual">
                        {{ mBusy ? '搜索中…' : '搜索' }}
                      </button>
                      <button v-if="currentMatch" class="mini" @click="clearMatch">清除匹配</button>
                    </div>
                    <p v-if="mSearched && !mResults.length" class="hint">没搜到，换个写法再试。</p>
                    <div v-if="mResults.length" v-box-scroll class="candbox">
                      <div
                        v-for="(c, ci) in mResults"
                        :key="ci"
                        class="cand"
                        :class="{ sel: !!currentMatch && currentMatch.pick === candidateId(c) }"
                        :title="c.title ? `${c.title} — ${c.artist}` : ''"
                        @click="applyMatch(c)"
                      >
                        <span class="csrc">{{ c.source }}</span>
                        <span class="cname">{{ c.title || '未知曲目' }}</span>
                        <span class="cart">{{ c.artist || '未知歌手' }}</span>
                        <span class="cdur">{{ c.duration > 1 ? fmtTime(c.duration) : '—' }}</span>
                        <span class="ctag" :class="{ off: !c.synced }">
                          {{ c.synced ? '时间轴' : '纯文本' }}
                        </span>
                      </div>
                    </div>
                    <p class="hint">手动匹配只影响当前这首，换到下一首会自动回到自动匹配。</p>
                  </div>

                  <!-- ------- 自动：现有的候选列表 ------- -->
                  <div v-else key="auto">
                  <p v-if="runtime.searching" class="hint">正在搜索，稍等一下…</p>

                  <div v-if="candList.length" v-box-scroll class="candbox">
                    <div
                      v-for="(c, ci) in candList"
                      :key="ci"
                      class="cand"
                      :class="{ sel: ci === selIndex }"
                      :title="c.title ? `${c.title} — ${c.artist}` : ''"
                      @click="pickCandidate(c)"
                    >
                      <span class="csrc">{{ c.source }}</span>
                      <span class="cname">{{ c.title || '未知曲目' }}</span>
                      <span class="cart">{{ c.artist || '未知歌手' }}</span>
                      <span class="cdur">{{ c.duration > 1 ? fmtTime(c.duration) : '—' }}</span>
                      <span class="ctag" :class="{ off: !c.synced }">
                        {{ c.synced ? '时间轴' : '纯文本' }}
                      </span>
                    </div>
                  </div>
                  <p v-else-if="ncmNativeLyric" class="hint">
                    由网易云增强提供原生歌词，不进行在线词源搜索。
                  </p>
                  <p v-else-if="runtime.ncmActive && runtime.notice === '正在获取原生歌词'" class="hint">
                    正在获取网易云原生歌词…
                  </p>
                  <p v-else-if="boardStale" class="hint">正在换成这首歌的搜索结果…</p>
                  <p v-else class="hint">还没有搜索结果。</p>
                  </div>
                  </transition>
                  </AutoH>

                  <h3>时钟偏移</h3>
                  <div class="row">
                    <span class="lbl">时间偏移</span>
                    <input
                      v-model.number="settings.lyric.offsetMs"
                      class="range"
                      type="range"
                      min="-3000"
                      max="3000"
                      step="50"
                      :disabled="runtime.ncmActive"
                    />
                    <span class="val">{{ settings.lyric.offsetMs }} ms</span>
                  </div>
                  <p class="hint">正数让歌词提前，负数让它延后。</p>
                  </template>

                  <!-- ------- 词源管理：排序 / 启停 / 导入本地 ------- -->
                  <template v-else-if="srcTab === 'sources'">
                  <p v-if="runtime.ncmActive" class="ncm-takeover-tip">
                    由网易云增强接管：各词源的启停与排序暂不可改（「网易云增强」本身在实验性设置里操作）。
                  </p>
                  <h3>词源排序</h3>
                  <div class="srclist" :class="{ off: runtime.searching, 'ncm-disabled': runtime.ncmActive }">
                    <div
                      v-for="(s, i) in settings.lyric.sources"
                      :key="s.id"
                      class="srcrow"
                      :class="{
                        dim: !s.enabled,
                        'drag-src': dragFrom === i,
                        'drop-before': dropLine === i,
                        'drop-after':
                          i === settings.lyric.sources.length - 1 &&
                          dropLine === settings.lyric.sources.length,
                      }"
                      :data-src-row="i"
                      @pointerdown="onSrcPointerDown($event, i)"
                    >
                      <span class="grab" title="按住拖动调整优先级">⋮⋮</span>
                      <span class="sname" :title="s.path || s.custom?.searchUrl || s.name">{{ s.name }}</span>
                      <span class="skind">{{ s.kind === 'local' ? '本地' : s.kind === 'custom' ? '自定义' : '内置' }}</span>
                      <label class="tinyswitch">
                        <input
                          type="checkbox"
                          :checked="s.enabled"
                          :disabled="runtime.searching"
                          @change="toggleSource(s.id, ($event.target as HTMLInputElement).checked)"
                        />
                        <i></i>
                      </label>
                      <button
                        v-if="s.kind !== 'builtin'"
                        class="rowdel"
                        :disabled="runtime.searching"
                        :title="s.kind === 'custom' ? '删除这个自定义词源' : '删除这个本地词源'"
                        @click="removeSource(s.id)"
                      >
                        删除
                      </button>
                    </div>
                  </div>
                  <div class="row srcadd">
                    <button class="mini" :disabled="runtime.searching" @click="addLocalSource">
                      导入本地词源
                    </button>
                  </div>
                  <p class="hint">长按可拖动排序，排在上面的优先使用。</p>
                  </template>

                  <!-- ------- 实验性设置：一行一个功能，点标题展开描述 ------- -->
                  <template v-else>
                  <p class="hint exp-tip">点击功能名称可展开详细描述。</p>
                  <div class="explist">
                    <ExpRow v-model:open="expOpen.clean" title="歌名清洗">
                      <template #ctl>
                        <label class="switch exp-switch">
                          <input
                            type="checkbox"
                            :checked="settings.lyric.titleClean"
                            @change="toggleTitleClean(($event.target as HTMLInputElement).checked)"
                          />
                          <i></i>
                        </label>
                      </template>
                      <p class="hint">
                        默认开启。搜索歌词前会把视频标题里常见的站点后缀、书名号、括注和「官方MV」之类装饰词去掉。播放器报的歌名本身很准时可以关掉，直接用原始歌名和歌手搜索。
                      </p>
                    </ExpRow>

                    <ExpRow v-model:open="expOpen.audio" title="音频检测辅助验证">
                      <template #ctl>
                        <label class="switch exp-switch">
                          <input
                            type="checkbox"
                            :checked="settings.lyric.audioProbe"
                            @change="toggleAudioProbe(($event.target as HTMLInputElement).checked)"
                          />
                          <i></i>
                        </label>
                      </template>
                      <p class="hint">
                        默认关闭。开启后读取当前播放器音频会话的输出电平，用来判断播放器是否真的在出声：缓冲、断网无声时更快冻结歌词进度，播放器只是不刷新进度但仍在出声时则继续跟随。探测不到（静音、独占模式等）会自动退回普通逻辑。
                      </p>
                    </ExpRow>

                    <ExpRow
                      v-model:open="expOpen.custom"
                      title="自定义在线词源"
                      :badge="customSources.length ? `已添加 ${customSources.length} 个` : ''"
                    >
                      <template #ctl>
                        <button type="button" class="mini" @click="expOpen.custom = !expOpen.custom">
                          {{ expOpen.custom ? '收起' : '展开' }}
                        </button>
                      </template>
                      <p class="hint">
                        接入任意返回 JSON 的在线歌词接口：自己填搜索 URL、JSON 路径和歌词 URL。只发 GET 请求，不发送 Cookie。添加后它会出现在「词源管理」里，可排序、启停和删除。
                      </p>
                      <div class="custom-bar">
                        <button type="button" class="mini" @click="openCustomAdd">＋ 添加自定义词源</button>
                        <button type="button" class="mini" @click="importCustom">导入</button>
                        <button type="button" class="linkbtn" @click="openCustomDoc">填写说明（GitHub）↗</button>
                      </div>
                      <div v-if="customSources.length" class="custom-list">
                        <div v-for="s in customSources" :key="s.id" class="custom-row">
                          <span class="cname" :title="s.custom?.searchUrl || s.name">{{ s.name }}</span>
                          <span class="ckind">自定义</span>
                          <button type="button" class="mini" @click="exportCustomOne(s)">导出</button>
                          <button type="button" class="mini" @click="openCustomEdit(s)">编辑</button>
                          <button type="button" class="rowdel" @click="removeSource(s.id)">删除</button>
                        </div>
                      </div>
                      <p v-else class="hint">还没有添加自定义词源。</p>
                    </ExpRow>

                    <ExpRow
                      id="exp-ncm"
                      v-model:open="expOpen.ncm"
                      title="网易云增强"
                      :badge="ncmInstalled && settings.lyric.ncmEnhance.enabled ? '已启用' : ''"
                      :update-badge="ncmStatusVal?.plugin_update_available ? '有更新' : ''"
                    >
                      <template #ctl>
                        <label class="switch exp-switch">
                          <input
                            type="checkbox"
                            :checked="settings.lyric.ncmEnhance.enabled"
                            :disabled="!ncmInstalled || ncmBusy"
                            @change="toggleNcm(($event.target as HTMLInputElement).checked)"
                          />
                          <i></i>
                        </label>
                      </template>
                      <p class="hint">
                        借助 BetterNCM 插件直接读取网易云客户端的播放进度、歌曲信息与原生歌词，并接管词板和任务栏歌词的播放控制与进度条拖动。需要网易云 2.10.x + BetterNCM 1.x；未连接或当前播放来源不是网易云时自动回退普通模式。
                      </p>
                      <p class="hint">
                        插件为独立开源项目（GPL-3.0），下载安装时会从 GitHub Release 获取最新插件包，校验通过后放入 BetterNCM 插件目录。
                      </p>
                      <div class="custom-bar">
                        <button type="button" class="linkbtn" @click="openNcmRepo">
                          插件仓库（GitHub）↗
                        </button>
                        <button type="button" class="linkbtn" @click="openBetterNcm">
                          了解 BetterNCM 项目（GitHub）↗
                        </button>
                      </div>
                      <template v-if="!ncmInstalled">
                        <p class="hint">
                          尚未安装增强插件。安装会往 BetterNCM 的插件目录写入插件文件，需要重启网易云后生效。
                        </p>
                        <div class="custom-bar">
                          <button type="button" class="mini" :disabled="ncmBusy" @click="openNcmRisk">
                            {{ ncmBusy ? ncmStageText : '下载安装' }}
                          </button>
                        </div>
                        <p v-if="ncmBusy" class="hint">正在{{ ncmStageText.replace('…', '') }}，请稍候…</p>
                      </template>
                      <template v-else>
                        <div class="ncm-lines">
                          <div class="ncm-line">
                            <span class="k">状态</span>
                            <span>{{ ncmStatusVal?.status || (settings.lyric.ncmEnhance.enabled ? '等待连接' : '已禁用') }}</span>
                          </div>
                          <div v-if="ncmStatusVal?.lyric_status" class="ncm-line">
                            <span class="k">歌词</span>
                            <span>{{ ncmStatusVal.lyric_status }}</span>
                          </div>
                          <div class="ncm-line">
                            <span class="k">插件</span>
                            <span>
                              {{ settings.lyric.ncmEnhance.pluginVersion || ncmStatusVal?.plugin_version || '—' }}
                              <template
                                v-if="settings.lyric.ncmEnhance.ncmVersion || ncmStatusVal?.ncm_version"
                              >
                                · 网易云 {{ settings.lyric.ncmEnhance.ncmVersion || ncmStatusVal?.ncm_version }}
                              </template>
                            </span>
                          </div>
                          <div class="ncm-line">
                            <span class="k">位置</span>
                            <span class="mono ncm-path" :title="settings.lyric.ncmEnhance.pluginPath">
                              {{ settings.lyric.ncmEnhance.pluginPath || ncmStatusVal?.plugin_path }}
                            </span>
                          </div>
                        </div>
                        <div class="custom-bar">
                          <button type="button" class="mini" @click="openNcmLocate">定位到插件位置</button>
                          <button
                            type="button"
                            class="mini"
                            :disabled="ncmChecking || ncmBusy"
                            @click="checkNcmUpdate(true)"
                          >
                            {{ ncmChecking ? '检查中…' : '检查更新' }}
                          </button>
                          <button type="button" class="mini" :disabled="ncmBusy" @click="openNcmRisk">
                            {{
                              ncmBusy
                                ? ncmStageText
                                : ncmStatusVal?.plugin_update_available
                                  ? '下载更新'
                                  : '重新安装'
                            }}
                          </button>
                        </div>
                        <p v-if="ncmBusy" class="hint">正在{{ ncmStageText.replace('…', '') }}，请稍候…</p>
                        <p v-if="ncmStatusVal?.plugin_update_available" class="hint">
                          插件有更新：已安装 {{ ncmStatusVal.plugin_installed_version || settings.lyric.ncmEnhance.pluginVersion }}，最新 {{ ncmStatusVal.plugin_latest_version || '—' }}。点「下载更新」即可更新，重启网易云后生效。
                        </p>
                        <p v-if="settings.lyric.ncmEnhance.enabled && ncmStatusVal && !ncmStatusVal.connected" class="hint">
                          插件装好后需要重启网易云音乐；若已重启仍未连接，请确认 BetterNCM 中该插件已启用、「启用数据桥」已打开。
                        </p>
                      </template>
                    </ExpRow>
                  </div>
                  </template>
                  </template>
                  <template v-else>
                  <div class="chips lv3">
                    <button class="chip" :class="{ on: dlMode === 'now' }" @click="dlMode = 'now'">
                      当前播放
                    </button>
                    <button class="chip" :class="{ on: dlMode === 'manual' }" @click="dlMode = 'manual'">
                      手动搜索
                    </button>
                  </div>

                  <AutoH>
                  <transition name="sw">
                  <div v-if="dlMode === 'now'" key="now">
                    <div class="row">
                      <span class="lbl">曲目</span>
                      <div class="grow muted">
                        {{ runtime.trackTitle ? `${runtime.trackTitle} — ${runtime.trackArtist}` : '当前没有在播放' }}
                      </div>
                      <button
                        class="mini"
                        :disabled="dlBusy || !runtime.trackTitle"
                        @click="downloadNow"
                      >
                        {{ dlBusy ? '下载中…' : '下载' }}
                      </button>
                    </div>
                  </div>

                  <div v-else key="manual">
                    <div class="row">
                      <span class="lbl">歌名</span>
                      <input
                        v-model="dlTitle"
                        class="txt"
                        type="text"
                        placeholder="必填"
                        @keyup.enter="searchDownload"
                      />
                    </div>
                    <div class="row">
                      <span class="lbl">歌手</span>
                      <input
                        v-model="dlArtist"
                        class="txt"
                        type="text"
                        placeholder="选填"
                        @keyup.enter="searchDownload"
                      />
                    </div>
                    <div class="row">
                      <span class="lbl">词源</span>
                      <AppPicker
                        :label="dlSrcLabel"
                        :items="dlSrcItems"
                        placeholder="搜索词源…"
                        empty="没有可用的词源（先去「歌词来源」里启用）"
                        @pick="dlSrc = $event"
                      />
                    </div>
                    <div class="row">
                      <span class="lbl"></span>
                      <button
                        class="mini"
                        :disabled="dlBusy || !dlTitle.trim() || !dlSrc"
                        @click="searchDownload"
                      >
                        {{ dlBusy ? '搜索中…' : '搜索' }}
                      </button>
                    </div>

                    <div v-if="dlResults.length" v-box-scroll class="dlbox">
                      <div v-for="(c, ci) in dlResults" :key="ci" class="dlrow">
                        <span class="csrc">{{ c.source }}</span>
                        <span class="dname" :title="c.title">{{ c.title || '未知曲目' }}</span>
                        <span class="dart" :title="c.artist">{{ c.artist || '未知歌手' }}</span>
                        <span class="cdur">{{ c.duration > 1 ? fmtTime(c.duration) : '—' }}</span>
                        <button class="dlbtn" :disabled="dlBusy" @click="downloadItem(c)">下载</button>
                      </div>
                    </div>
                    <p v-else-if="dlSearched && !dlBusy" class="hint">没有搜到合适的歌词。</p>
                  </div>
                  </transition>
                  </AutoH>

                  <h3>输出</h3>
                  <div class="row">
                    <span class="lbl">目录</span>
                    <div class="grow muted" :title="outDir">{{ outDir || '—' }}</div>
                    <button class="mini" @click="openOutDir">打开</button>
                  </div>
                  <div class="row">
                    <span class="lbl">命名格式</span>
                    <div class="chips">
                      <button
                        class="chip"
                        :class="{ on: settings.download.nameFmt === 'artist-title' }"
                        @click="setNameFmt('artist-title')"
                      >
                        歌手 - 歌名
                      </button>
                      <button
                        class="chip"
                        :class="{ on: settings.download.nameFmt === 'title-artist' }"
                        @click="setNameFmt('title-artist')"
                      >
                        歌名 - 歌手
                      </button>
                    </div>
                  </div>
                  <p class="hint">
                    保存为 .lrc 文件。歌词来自第三方曲库，可能存在错字、缺句或时间轴偏差。
                  </p>
                  </template>
                </div>
              </transition>
            </section>

            <!-- ---------------------------------------------------- 游戏模式 -->
            <section v-show="tab === 'game'">
              <h3>游戏模式 <em class="betatag">BETA</em></h3>
              <p class="hint">测试功能，可能出现问题。</p>

              <div class="row">
                <span class="lbl">添加程序</span>
                <AppPicker
                  label="从列表里选一个程序或从文件指定 exe"
                  :items="procItems"
                  footer="从文件选择…"
                  placeholder="搜索程序名…"
                  empty="没读到程序（可能刚打开，稍等一下）"
                  @pick="addProc"
                  @footer="browseExe"
                />
              </div>

              <h3>已标记的程序</h3>
              <div v-if="settings.game.marked.length" class="gamelist">
                <div v-for="g in settings.game.marked" :key="g.path" class="gameblock">
                  <div class="gamerow">
                    <span class="gname" :title="g.path">{{ g.name }}</span>
                    <label class="gcheck">
                      <input
                        type="checkbox"
                        :checked="g.hide"
                        @change="toggleHide(g, ($event.target as HTMLInputElement).checked)"
                      />
                      <span>关闭词板</span>
                    </label>
                    <label class="gcheck">
                      <input
                        type="checkbox"
                        :checked="!g.useGlobal"
                        @change="togglePerApp(g, ($event.target as HTMLInputElement).checked)"
                      />
                      <span>单独设置</span>
                    </label>
                    <button class="rowdel" @click="removeMarked(g.path)">删除</button>
                  </div>
                  <Collapse :show="!g.useGlobal && !!g.over">
                    <div v-if="g.over" class="gopts">
                      <GameOpts
                        :opts="g.over as GameOverrides"
                        :media-ready="settings.media.show"
                        :info-ready="infoTextOn || (settings.info.show && settings.info.coverOn)"
                        :bg-ready="settings.glass.always"
                      />
                    </div>
                  </Collapse>
                </div>
              </div>
              <p v-else class="hint">还没有标记任何程序。</p>

              <h3>设置</h3>
              <GameOpts
                :opts="settings.game"
                :media-ready="settings.media.show"
                :info-ready="infoTextOn || (settings.info.show && settings.info.coverOn)"
                :bg-ready="settings.glass.always"
              />
            </section>

            <!-- ---------------------------------------------------- 外观 -->
            <section v-show="tab === 'look'">
              <!-- 总开关：关掉就等于"不要这个功能"，下面的二级页签全部禁用 -->
              <div class="swrow single master">
                <label class="switch">
                  <span>启用歌词面板</span>
                  <input v-model="settings.board.on" type="checkbox" />
                  <i></i>
                </label>
              </div>

              <div class="seg subtabs" :class="{ off: !settings.board.on }">
                <button
                  v-for="t in LOOK_TABS"
                  :key="t.k"
                  :class="{ on: lookTab === t.k }"
                  :disabled="!settings.board.on"
                  @click="lookTab = t.k"
                >
                  {{ t.label }}
                </button>
              </div>

              <transition name="lk" mode="out-in">
                <div :key="lookTab" class="lkpane">
                  <!-- ------------------------------------------------ 常规（词板自己的） -->
                  <template v-if="lookTab === 'general'">
                    <Collapse :show="settings.board.on">
                    <div class="set-card">
                    <h3>显示时机</h3>
                    <div class="swrow single">
                      <label class="switch">
                        <span>无播放时关闭词板</span>
                        <input
                          type="checkbox"
                          :checked="settings.behavior.hideWhenIdle"
                          @change="toggleHideWhenIdle(($event.target as HTMLInputElement).checked)"
                        />
                        <i></i>
                      </label>
                    </div>
                    <Collapse :show="settings.behavior.hideWhenIdle">
                      <p class="hint">
                        没有播放时词板整个关闭；有歌在放但没有歌词时会留着信息和控件。
                      </p>
                    </Collapse>
                    <!-- 两个并列开关同一行：左=暂停隐藏+延迟，右=悬停恢复+停留时长 -->
                    <div class="swrow pause-row">
                      <div class="paircell">
                        <label class="switch">
                          <span>暂停时隐藏歌词与控件</span>
                          <input
                            type="checkbox"
                            :checked="settings.behavior.hideOnPause"
                            @change="
                              settings.behavior.hideOnPause = ($event.target as HTMLInputElement)
                                .checked
                            "
                          />
                          <i></i>
                        </label>
                        <div v-if="settings.behavior.hideOnPause" class="numgrp">
                          <span class="lbl auto">延迟</span>
                          <input
                            class="num"
                            type="number"
                            min="1"
                            max="3600"
                            :value="delayDraft"
                            @input="onDelayDraftInput"
                            @change="onPauseDelayInput"
                          />
                          <span class="val unit">秒</span>
                        </div>
                      </div>
                      <div class="paircell">
                        <label class="switch">
                          <span>鼠标悬停时恢复</span>
                          <input
                            type="checkbox"
                            :checked="settings.behavior.hideOnPauseHover"
                            @change="
                              settings.behavior.hideOnPauseHover = (
                                $event.target as HTMLInputElement
                              ).checked
                            "
                          />
                          <i></i>
                        </label>
                        <div v-if="settings.behavior.hideOnPauseHover" class="numgrp">
                          <span class="lbl auto">悬停</span>
                          <input
                            class="num"
                            type="number"
                            min="0"
                            max="30"
                            step="0.5"
                            :value="hoverSecDraft"
                            @input="onHoverSecInput"
                            @change="onHoverSecChange"
                          />
                          <span class="val unit">秒</span>
                        </div>
                      </div>
                    </div>
                    <Collapse :show="settings.behavior.hideOnPause">
                      <div class="row">
                        <span class="lbl">同时隐藏</span>
                        <div class="grow partchips">
                          <button
                            class="chipbtn"
                            :class="{ on: settings.behavior.hideOnPauseParts.cover }"
                            @click="
                              settings.behavior.hideOnPauseParts.cover =
                                !settings.behavior.hideOnPauseParts.cover
                            "
                          >
                            封面
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.behavior.hideOnPauseParts.meta }"
                            @click="
                              settings.behavior.hideOnPauseParts.meta =
                                !settings.behavior.hideOnPauseParts.meta
                            "
                          >
                            歌名歌手
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.behavior.hideOnPauseParts.media }"
                            @click="
                              settings.behavior.hideOnPauseParts.media =
                                !settings.behavior.hideOnPauseParts.media
                            "
                          >
                            媒体控件
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.behavior.hideOnPauseParts.progress }"
                            @click="
                              settings.behavior.hideOnPauseParts.progress =
                                !settings.behavior.hideOnPauseParts.progress
                            "
                          >
                            进度条
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.behavior.hideOnPauseParts.viz }"
                            @click="
                              settings.behavior.hideOnPauseParts.viz =
                                !settings.behavior.hideOnPauseParts.viz
                            "
                          >
                            音频可视化
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>
                      <p class="hint">
                        暂停超过这个时间就先把歌词收起来，点选的这些也一起隐藏（不选则保留）。开启「鼠标悬停时恢复」后，鼠标在词板上停够设定时间会重新显示（锁定也生效），移开后重新隐藏。
                      </p>
                    </Collapse>

                    </div>
                    <div class="set-card">
                    <h3>锁定与置顶</h3>
                    <div class="swrow">
                      <label class="switch">
                        <span>锁定词板</span>
                        <input
                          type="checkbox"
                          :checked="settings.behavior.locked"
                          @change="toggleLocked(($event.target as HTMLInputElement).checked)"
                        />
                        <i></i>
                      </label>
                      <label class="switch">
                        <span>总在最前</span>
                        <input
                          type="checkbox"
                          :checked="settings.behavior.alwaysOnTop"
                          @change="
                            toggleAlwaysOnTop(($event.target as HTMLInputElement).checked)
                          "
                        />
                        <i></i>
                      </label>
                    </div>
                    <p class="hint">锁定后鼠标穿过词板，不再挡住下面的窗口。</p>

                    </div>
                    <div class="set-card">
                    <h3>位置</h3>
                    <div class="row">
                      <span class="lbl">词板位置</span>
                      <div class="grow"></div>
                      <button class="mini" @click="resetPos">移回屏幕中央</button>
                    </div>
                    <p class="hint">拖到屏幕外面找不回来时点这里。</p>
                    </div>
                    </Collapse>
                  </template>

                  <!-- ------------------------------------------------ 文本 -->
                  <template v-else-if="lookTab === 'text'">
                    <div class="set-card">
                    <h3>显示内容</h3>
                    <div class="swrow three">
                      <label class="switch">
                        <span>歌词旋转</span>
                        <input
                          type="checkbox"
                          :checked="settings.view.rotate"
                          @change="toggleRotate(($event.target as HTMLInputElement).checked)"
                        />
                        <i></i>
                      </label>
                      <label class="switch">
                        <span>歌词翻译</span>
                        <input v-model="settings.view.translation" type="checkbox" />
                        <i></i>
                      </label>
                      <label class="switch">
                        <span>逐字高亮</span>
                        <input v-model="settings.view.karaoke" type="checkbox" />
                        <i></i>
                      </label>
                    </div>
                    <Collapse :show="settings.view.karaoke">
                      <p class="hint">没有逐字时间轴时，按这一句的时长平均点亮。</p>
                    </Collapse>

                    </div>
                    <div class="set-card">
                    <h3>字体与排版</h3>
                    <div class="row">
                      <span class="lbl">字体</span>
                      <FontSelect
                        v-model="settings.appearance.fontFamily"
                        :fonts="fonts"
                        :curated="CURATED"
                      />
                      <span class="val"></span>
                    </div>

                    <div class="cols">
                      <div class="row">
                        <span class="lbl">字号</span>
                        <RangeNum
                          v-model="settings.appearance.fontSize"
                          :min="14"
                          :max="96"
                          :step="1"
                          unit="px"
                        />
                      </div>
                      <div class="row">
                        <span class="lbl">字重</span>
                        <RangeNum
                          v-model="settings.appearance.fontWeight"
                          :min="300"
                          :max="900"
                          :step="100"
                        />
                      </div>
                    </div>

                    <div class="cols">
                      <div class="row">
                        <span class="lbl">行距</span>
                        <RangeNum
                          v-model="settings.appearance.lineHeight"
                          :min="26"
                          :max="140"
                          :step="1"
                          unit="px"
                        />
                      </div>
                      <div class="row">
                        <span class="lbl">垂直</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: settings.appearance.vAlign === 'top' }"
                            @click="settings.appearance.vAlign = 'top'"
                          >
                            顶部
                          </button>
                          <button
                            :class="{ on: settings.appearance.vAlign === 'center' }"
                            @click="settings.appearance.vAlign = 'center'"
                          >
                            居中
                          </button>
                        </div>
                      </div>
                    </div>

                    <div class="row">
                      <span class="lbl">水平</span>
                      <div class="seg grow">
                        <button
                          v-for="al in H_ALIGNS"
                          :key="al.k"
                          :class="{ on: settings.appearance.align === al.k }"
                          @click="settings.appearance.align = al.k"
                        >
                          {{ al.label }}
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>

                    <div class="row">
                      <span class="lbl">太长时</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: overflowMode === 'shrink' }"
                          @click="setOverflow('shrink')"
                        >
                          自动缩小
                        </button>
                        <button
                          :class="{ on: overflowMode === 'wrap' }"
                          @click="setOverflow('wrap')"
                        >
                          自动换行
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>

                    </div>
                    <div class="set-card">
                    <h3>颜色</h3>
                    <div class="row">
                      <span class="lbl">颜色来源</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.appearance.colorMode === 'fixed' }"
                          @click="setColorMode('fixed')"
                        >
                          单色
                        </button>
                        <button
                          :class="{ on: settings.appearance.colorMode === 'cover' }"
                          @click="setColorMode('cover')"
                        >
                          封面取色
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>

                    <Collapse :show="coverColorOn">
                      <div class="row">
                        <span class="lbl">加深 / 变浅</span>
                        <RangeNum
                          v-model="settings.appearance.coverTint"
                          :min="-100"
                          :max="100"
                          :step="5"
                        />
                      </div>
                    </Collapse>

                    <!-- 封面取色时下面这些都由封面色算出来，只展示不给改 -->
                    <div class="dimmed" :class="{ on: coverColorOn }">
                      <div class="row">
                        <span class="lbl">模板</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: activePreset === 'light' }"
                            :disabled="coverColorOn"
                            @click="applyPreset('light')"
                          >
                            白字
                          </button>
                          <button
                            :class="{ on: activePreset === 'dark' }"
                            :disabled="coverColorOn"
                            @click="applyPreset('dark')"
                          >
                            黑字
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>

                      <div class="cols">
                        <div class="row">
                          <span class="lbl">当前行</span>
                          <label class="color" :class="{ off: coverColorOn }">
                            <input
                              type="color"
                              :value="coverColorOn ? lc.current : settings.appearance.colorCurrent"
                              :disabled="coverColorOn"
                              @input="
                                settings.appearance.colorCurrent = ($event.target as HTMLInputElement).value
                              "
                            />
                            <em>{{ coverColorOn ? lc.current : settings.appearance.colorCurrent }}</em>
                          </label>
                        </div>
                        <div class="row">
                          <span class="lbl">其余行</span>
                          <label class="color" :class="{ off: coverColorOn }">
                            <input
                              type="color"
                              :value="coverColorOn ? lc.other : settings.appearance.colorOther"
                              :disabled="coverColorOn"
                              @input="
                                settings.appearance.colorOther = ($event.target as HTMLInputElement).value
                              "
                            />
                            <em>{{ coverColorOn ? lc.other : settings.appearance.colorOther }}</em>
                          </label>
                        </div>
                      </div>

                    <Collapse :show="show.ktvColor">
                      <div class="cols">
                        <div class="row">
                          <span class="lbl">逐字高亮</span>
                          <label class="color" :class="{ off: coverColorOn }">
                            <input
                              type="color"
                              :value="
                                coverColorOn ? lc.highlight : settings.appearance.colorHighlight
                              "
                              :disabled="coverColorOn"
                              @input="
                                settings.appearance.colorHighlight = ($event.target as HTMLInputElement)
                                  .value
                              "
                            />
                            <em>{{
                              coverColorOn ? lc.highlight : settings.appearance.colorHighlight
                            }}</em>
                          </label>
                        </div>
                      </div>
                    </Collapse>

                    </div>

                    <!-- 描边宽度放在 .dimmed 外面：封面取色时颜色由算法自动配，
                         但粗细是用户自己的审美选择，不该跟着一起被禁用 -->
                    </div>
                    <div class="set-card">
                    <h3>描边与阴影</h3>
                    <div class="row">
                      <span class="lbl">描边</span>
                      <RangeNum
                        v-model="settings.appearance.strokeWidth"
                        :min="0"
                        :max="5"
                        :step="0.1"
                        :decimals="1"
                      />
                      <transition name="pop">
                        <label
                          v-if="settings.appearance.strokeWidth > 0"
                          class="color sw"
                          :class="{ off: coverColorOn }"
                          :title="coverColorOn ? '封面取色时配色跟着字色自动走' : ''"
                        >
                          <input
                            type="color"
                            :value="coverColorOn ? lc.stroke : settings.appearance.strokeColor"
                            :disabled="coverColorOn"
                            @input="
                              settings.appearance.strokeColor = ($event.target as HTMLInputElement).value
                            "
                          />
                        </label>
                      </transition>
                    </div>

                    <div class="row">
                      <span class="lbl">阴影</span>
                      <RangeNum
                        v-model="settings.appearance.shadow"
                        :min="0"
                        :max="1"
                        :step="0.01"
                        :decimals="2"
                      />
                      <transition name="pop">
                        <label v-if="settings.appearance.shadow > 0" class="color sw">
                          <input
                            type="color"
                            :value="settings.appearance.shadowColor"
                            @input="
                              settings.appearance.shadowColor = ($event.target as HTMLInputElement).value
                            "
                          />
                        </label>
                      </transition>
                    </div>
                    </div>
                  </template>

                  <!-- ------------------------------------------------ 布局 -->
                  <template v-else-if="lookTab === 'layout'">
                    <p v-if="parkMode" class="hint">
                      请先关闭「无播放时关闭词板」或开始播放后再调整相关设置
                    </p>
                    <div class="dimmed" :class="{ on: parkMode }">
                      <div class="set-card">
                      <h3>尺寸</h3>
                      <div class="cols">
                        <div class="row">
                          <span class="lbl">宽度</span>
                          <RangeNum
                            v-model="settings.window.width"
                            :min="320"
                            :max="1400"
                            :step="10"
                            unit="px"
                          />
                        </div>
                        <div class="row">
                          <span class="lbl">高度</span>
                          <RangeNum
                            v-model="settings.window.height"
                            :min="90"
                            :max="620"
                            :step="10"
                            unit="px"
                          />
                        </div>
                      </div>
                      <div class="row">
                        <span class="lbl">可显示</span>
                        <div class="grow muted">当前大约可显示 {{ capacity }} 行歌词</div>
                      </div>
                      </div>
                      <div class="set-card">
                      <h3>背景</h3>
                      <div class="row">
                        <span class="lbl">不透明度</span>
                        <RangeNum
                          v-model="settings.glass.alpha"
                          :min="0"
                          :max="0.92"
                          :step="0.01"
                          :decimals="2"
                        />
                      </div>
                      <div class="swrow single">
                        <label class="switch">
                          <span>背景常显</span>
                          <input
                            type="checkbox"
                            :checked="settings.glass.always"
                            @change="toggleGlassAlways(($event.target as HTMLInputElement).checked)"
                          />
                          <i></i>
                        </label>
                      </div>
                      <div class="row">
                        <span class="lbl">背景颜色</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: !settings.glass.autoColor }"
                            @click="settings.glass.autoColor = false"
                          >
                            单色
                          </button>
                          <button
                            :class="{ on: settings.glass.autoColor }"
                            @click="settings.glass.autoColor = true"
                          >
                            封面取色
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>
                      <div class="row">
                        <span class="lbl"></span>
                        <!-- 色块显示的是"实际会用到的颜色"（从封面取色时是取到的那一个），
                             原生调色板方块浮在上面当点击区，不参与显示 -->
                        <label class="color pv" :class="{ off: settings.glass.autoColor }">
                          <span class="pvsw" :style="{ background: autoTint }"></span>
                          <input
                            type="color"
                            :value="settings.glass.tint"
                            :disabled="settings.glass.autoColor"
                            @input="settings.glass.tint = ($event.target as HTMLInputElement).value"
                          />
                          <em>{{ autoTint }}</em>
                        </label>
                        <span class="val"></span>
                      </div>
                      </div>
                    </div>
                  </template>

                  <!-- ------------------------------------------------ 动效 -->
                  <template v-else-if="lookTab === 'motion'">
                    <div class="set-card">
                    <h3>歌词动效</h3>
                    <div class="cols">
                      <div class="row">
                        <span class="lbl">当前行放大</span>
                        <RangeNum
                          v-model="settings.appearance.currentScale"
                          :min="1"
                          :max="1.6"
                          :step="0.01"
                          :decimals="2"
                        />
                      </div>
                      <Collapse :show="show.blur">
                        <div class="row">
                          <span class="lbl">模糊强度</span>
                          <RangeNum
                            v-model="settings.appearance.blurStep"
                            :min="0"
                            :max="2.5"
                            :step="0.1"
                            :decimals="1"
                          />
                        </div>
                      </Collapse>
                    </div>
                    <Collapse :show="show.fade">
                      <div class="row">
                        <span class="lbl">淡出速度</span>
                        <RangeNum
                          v-model="settings.appearance.fadeStep"
                          :min="0.04"
                          :max="0.35"
                          :step="0.01"
                          :decimals="2"
                        />
                      </div>
                    </Collapse>
                    </div>

                    <div class="set-card">
                    <div class="swrow single viz-master">
                      <label class="switch">
                        <span>音频可视化</span>
                        <input v-model="settings.viz.on" type="checkbox" />
                        <i></i>
                      </label>
                    </div>
                    <Collapse :show="settings.viz.on">
                      <Collapse :show="settings.viz.on">
                        <div class="set-sub">
                        <div class="set-sub-title">显示位置</div>
                        <div class="row">
                          <span class="lbl">位置</span>
                          <div class="seg grow four">
                            <button
                              :class="{ on: settings.viz.wavePos === 'bar' }"
                              @click="settings.viz.wavePos = 'bar'"
                            >
                              进度条
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePos === 'top' }"
                              @click="settings.viz.wavePos = 'top'"
                            >
                              上
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePos === 'center' }"
                              @click="settings.viz.wavePos = 'center'"
                            >
                              居中
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePos === 'bottom' }"
                              @click="settings.viz.wavePos = 'bottom'"
                            >
                              下
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                        <div class="row">
                          <span class="lbl">歌词隐藏时</span>
                          <div class="seg grow hiddenpos">
                            <button
                              :class="{ on: settings.viz.wavePosHidden === 'top' }"
                              @click="settings.viz.wavePosHidden = 'top'"
                            >
                              上
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePosHidden === 'center' }"
                              @click="settings.viz.wavePosHidden = 'center'"
                            >
                              居中
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePosHidden === 'bottom' }"
                              @click="settings.viz.wavePosHidden = 'bottom'"
                            >
                              下
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePosHidden === 'bar' }"
                              @click="settings.viz.wavePosHidden = 'bar'"
                            >
                              跟随进度条
                            </button>
                            <button
                              :class="{ on: settings.viz.wavePosHidden === 'same' }"
                              @click="settings.viz.wavePosHidden = 'same'"
                            >
                              原位置
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                        <div class="row">
                          <span class="lbl">上下偏移</span>
                          <RangeNum
                            v-model="settings.viz.waveOffset"
                            :min="-160"
                            :max="160"
                            :step="2"
                            unit="px"
                          />
                        </div>
                        </div>
                        <div class="set-sub">
                        <div class="set-sub-title">波形外观</div>
                        <div class="row">
                          <span class="lbl">跳动方向</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.viz.waveDir === 'up' }"
                              @click="settings.viz.waveDir = 'up'"
                            >
                              上
                            </button>
                            <button
                              :class="{ on: settings.viz.waveDir === 'down' }"
                              @click="settings.viz.waveDir = 'down'"
                            >
                              下
                            </button>
                            <button
                              :class="{ on: settings.viz.waveDir === 'both' }"
                              @click="settings.viz.waveDir = 'both'"
                            >
                              上下
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                        <div class="row">
                          <span class="lbl">宽度</span>
                          <RangeNum
                            v-model="settings.viz.waveWidth"
                            :min="60"
                            :max="100"
                            :step="5"
                            unit="%"
                          />
                        </div>
                        <div class="row">
                          <span class="lbl">段数</span>
                          <RangeNum
                            v-model="settings.viz.waveBands"
                            :min="16"
                            :max="96"
                            :step="8"
                          />
                        </div>
                        <div class="cols">
                          <div class="row">
                            <span class="lbl">最高高度</span>
                            <RangeNum
                              v-model="settings.viz.barMaxH"
                              :min="12"
                              :max="200"
                              :step="2"
                              unit="px"
                            />
                          </div>
                          <div class="row">
                            <span class="lbl">最低高度</span>
                            <RangeNum
                              v-model="settings.viz.barMinH"
                              :min="0"
                              :max="60"
                              :step="1"
                              unit="px"
                            />
                          </div>
                        </div>
                        <div class="cols">
                          <div class="row">
                            <span class="lbl">柱宽</span>
                            <RangeNum
                              v-model="settings.viz.barWidth"
                              :min="20"
                              :max="100"
                              :step="2"
                              unit="%"
                            />
                          </div>
                          <div class="row">
                            <span class="lbl">不透明度</span>
                            <RangeNum
                              v-model="settings.viz.waveAlpha"
                              :min="0"
                              :max="100"
                              :step="5"
                            />
                          </div>
                        </div>
                        <div class="row">
                          <span class="lbl">取色</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.viz.waveColorMode === 'fixed' }"
                              @click="settings.viz.waveColorMode = 'fixed'"
                            >
                              单色
                            </button>
                            <button
                              :class="{ on: settings.viz.waveColorMode === 'rainbow' }"
                              @click="settings.viz.waveColorMode = 'rainbow'"
                            >
                              彩色
                            </button>
                            <button
                              :class="{ on: settings.viz.waveColorMode === 'cover' }"
                              @click="settings.viz.waveColorMode = 'cover'"
                            >
                              从封面
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                        <div v-if="settings.viz.waveColorMode === 'fixed'" class="row">
                          <span class="lbl">颜色</span>
                          <label class="color">
                            <input
                              type="color"
                              :value="settings.viz.waveColor"
                              @input="
                                settings.viz.waveColor = ($event.target as HTMLInputElement).value
                              "
                            />
                            <em>{{ settings.viz.waveColor }}</em>
                          </label>
                          <span class="val"></span>
                        </div>
                        <div v-if="settings.viz.waveColorMode === 'rainbow'" class="row">
                          <span class="lbl">滚动速度</span>
                          <RangeNum
                            v-model="settings.viz.waveScroll"
                            :min="0"
                            :max="100"
                            :step="2"
                          />
                        </div>
                        <div v-else-if="settings.viz.waveColorMode === 'cover'" class="row">
                          <span class="lbl">加深 / 变浅</span>
                          <RangeNum
                            v-model="settings.viz.coverTint"
                            :min="-100"
                            :max="100"
                            :step="5"
                          />
                        </div>
                        <div class="swrow single">
                          <label class="switch">
                            <span>峰值残留</span>
                            <input v-model="settings.viz.wavePeak" type="checkbox" />
                            <i></i>
                          </label>
                        </div>
                      </div>
                      </Collapse>

                      <div class="set-sub">
                      <div class="set-sub-title">响应</div>
                      <div class="row">
                        <span class="lbl">响应</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: settings.viz.smooth === 'follow' }"
                            @click="settings.viz.smooth = 'follow'"
                          >
                            跟手
                          </button>
                          <button
                            :class="{ on: settings.viz.smooth === 'soft' }"
                            @click="settings.viz.smooth = 'soft'"
                          >
                            柔和
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>
                      </div>
                    </Collapse>
                    </div>
                  </template>

                  <!-- -------------------------------------------- 歌词信息 -->
                  <template v-else-if="lookTab === 'info'">
                    <div class="set-card">
                    <div class="swrow single">
                      <label class="switch">
                        <span>显示歌词信息</span>
                        <input v-model="settings.info.show" type="checkbox" />
                        <i></i>
                      </label>
                    </div>

                    <Collapse :show="settings.info.show">
                      <div class="row">
                        <span class="lbl">显示</span>
                        <div class="grow partchips">
                          <button
                            class="chipbtn"
                            :class="{ on: settings.info.coverOn }"
                            @click="toggleInfoPart('cover')"
                          >
                            封面
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.info.titleOn }"
                            @click="toggleInfoPart('title')"
                          >
                            歌名
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.info.artistOn }"
                            @click="toggleInfoPart('artist')"
                          >
                            歌手
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>
                      <p v-if="infoPartsNone" class="hint">三项都关着，这一条就不会占位置。</p>

                      <div class="cols">
                        <div class="row">
                          <span class="lbl">位置</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.info.pos === 'top' }"
                              @click="settings.info.pos = 'top'"
                            >
                              顶部
                            </button>
                            <button
                              :class="{ on: settings.info.pos === 'bottom' }"
                              @click="settings.info.pos = 'bottom'"
                            >
                              底部
                            </button>
                          </div>
                        </div>
                        <div class="row">
                          <span class="lbl">无歌词时</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.info.emptyPos === 'top' }"
                              @click="settings.info.emptyPos = 'top'"
                            >
                              顶部
                            </button>
                            <button
                              :class="{ on: settings.info.emptyPos === 'bottom' }"
                              @click="settings.info.emptyPos = 'bottom'"
                            >
                              底部
                            </button>
                          </div>
                        </div>
                      </div>

                      <!-- 位置相关项只在自己那项开着时出现 -->
                      <Collapse :show="settings.info.coverOn">
                        <div class="row">
                          <span class="lbl">封面位置</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.info.coverSide === 'left' }"
                              @click="settings.info.coverSide = 'left'"
                            >
                              左侧
                            </button>
                            <button
                              :class="{ on: settings.info.coverSide === 'right' }"
                              @click="settings.info.coverSide = 'right'"
                            >
                              右侧
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                      </Collapse>

                      <Collapse :show="settings.info.titleOn || settings.info.artistOn">
                        <div class="row">
                          <span class="lbl">文字对齐</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.info.text === 'left' }"
                              @click="settings.info.text = 'left'"
                            >
                              左
                            </button>
                            <button
                              :class="{ on: settings.info.text === 'center' }"
                              :disabled="settings.media.show"
                              @click="settings.info.text = 'center'"
                            >
                              中
                            </button>
                            <button
                              :class="{ on: settings.info.text === 'right' }"
                              @click="settings.info.text = 'right'"
                            >
                              右
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                        <p v-if="infoPartsSingle" class="hint">
                          只显示一项时，那一行会独占整个信息栏的高度。
                        </p>
                      </Collapse>

                      <div class="row">
                        <span class="lbl">文字颜色</span>
                        <label class="color">
                          <input
                            type="color"
                            :value="settings.info.color"
                            @input="settings.info.color = ($event.target as HTMLInputElement).value"
                          />
                          <em>{{ settings.info.color }}</em>
                        </label>
                        <span class="val"></span>
                      </div>
                    </Collapse>
                    </div>
                  </template>

                  <!-- -------------------------------------------- 媒体控件 -->
                  <template v-else>
                    <div class="set-card">
                    <div class="swrow single">
                      <label class="switch">
                        <span>显示媒体控件</span>
                        <input
                          type="checkbox"
                          :checked="settings.media.show"
                          @change="toggleMedia(($event.target as HTMLInputElement).checked)"
                        />
                        <i></i>
                      </label>
                    </div>

                    <Collapse :show="settings.media.show">
                      <div class="row">
                        <span class="lbl">显示部件</span>
                        <div class="grow partchips">
                          <button
                            class="chipbtn"
                            :class="{ on: settings.media.parts.prev }"
                            @click="togglePart('prev')"
                          >
                            上一曲
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.media.parts.toggle }"
                            @click="togglePart('toggle')"
                          >
                            播放
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.media.parts.next }"
                            @click="togglePart('next')"
                          >
                            下一曲
                          </button>
                          <button
                            class="chipbtn"
                            :class="{ on: settings.media.parts.bar }"
                            @click="togglePart('bar')"
                          >
                            进度条
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>

                      <Collapse :show="!infoTextOn">
                        <div class="row">
                          <span class="lbl">控件位置</span>
                          <div class="seg grow">
                            <button
                              :class="{ on: settings.media.side === 'left' }"
                              @click="settings.media.side = 'left'"
                            >
                              左
                            </button>
                            <button
                              :class="{ on: settings.media.side === 'right' }"
                              @click="settings.media.side = 'right'"
                            >
                              右
                            </button>
                          </div>
                          <span class="val"></span>
                        </div>
                      </Collapse>

                      <div class="row">
                        <span class="lbl">进度条位置</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: settings.media.bar === 'top' }"
                            @click="settings.media.bar = 'top'"
                          >
                            顶部
                          </button>
                          <button
                            :class="{ on: settings.media.bar === 'bottom' }"
                            @click="settings.media.bar = 'bottom'"
                          >
                            底部
                          </button>
                          <button
                            :class="{ on: settings.media.bar === 'follow' }"
                            @click="settings.media.bar = 'follow'"
                          >
                            跟随信息
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>

                      <div class="row">
                        <span class="lbl">显示时机</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: settings.media.mode === 'always' }"
                            @click="setMediaMode('always')"
                          >
                            一直显示
                          </button>
                          <button
                            :class="{ on: settings.media.mode === 'hover' }"
                            @click="setMediaMode('hover')"
                          >
                            悬停时显示
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>

                      <!-- 两个并列开关用 .swrow（两列，中间留出和别处一样的空隙） -->
                      <div class="swrow">
                        <label class="switch" :class="{ dis: settings.media.mode === 'hover' }">
                          <span>锁定时可点击</span>
                          <input
                            type="checkbox"
                            :checked="settings.media.lockedClickable"
                            :disabled="settings.media.mode === 'hover'"
                            @change="
                              settings.media.lockedClickable = ($event.target as HTMLInputElement)
                                .checked
                            "
                          />
                          <i></i>
                        </label>
                        <div class="paircell">
                          <template
                            v-if="settings.media.lockedClickable && settings.media.mode !== 'hover'"
                          >
                            <label class="switch">
                              <span>延迟点击</span>
                              <input
                                type="checkbox"
                                :checked="settings.media.clickDelay"
                                @change="
                                  settings.media.clickDelay = ($event.target as HTMLInputElement)
                                    .checked
                                "
                              />
                              <i></i>
                            </label>
                            <div v-if="settings.media.clickDelay" class="numgrp">
                              <input
                                v-model.number="settings.media.clickDelaySec"
                                class="num"
                                type="number"
                                min="0"
                                max="30"
                                step="0.1"
                              />
                              <span class="val unit">秒</span>
                            </div>
                          </template>
                        </div>
                      </div>
                      <p
                        v-if="settings.media.lockedClickable && settings.media.clickDelay && settings.media.mode !== 'hover'"
                        class="hint"
                      >
                        鼠标要在词板上停够这么久，点击才会落到控件上；路过时点不穿。
                      </p>

                      <div class="swrow single">
                        <label class="switch">
                          <span>控件底色跟随取色</span>
                          <input
                            type="checkbox"
                            :checked="settings.media.tint"
                            @change="settings.media.tint = ($event.target as HTMLInputElement).checked"
                          />
                          <i></i>
                        </label>
                      </div>

                      <div class="swrow single">
                        <label class="switch">
                          <span>进度条跟随取色</span>
                          <input
                            type="checkbox"
                            :checked="settings.media.barTint"
                            @change="
                              settings.media.barTint = ($event.target as HTMLInputElement).checked
                            "
                          />
                          <i></i>
                        </label>
                      </div>
                    </Collapse>
                    </div>
                  </template>
                </div>
              </transition>
            </section>

                        <!-- ---------------------------------------------------- 任务栏歌词 -->
            <section v-show="tab === 'tray'">
              <!-- 总开关放到页签上面：跟「歌词面板」一致，关掉就等于不要这个功能 -->
              <div class="swrow single master">
                <label class="switch">
                  <span>启用任务栏歌词</span>
                  <input v-model="settings.tray.on" type="checkbox" />
                  <i></i>
                </label>
              </div>

              <div class="seg subtabs" :class="{ off: !settings.tray.on }">
                <button
                  v-for="t in TRAY_TABS"
                  :key="t.k"
                  :class="{ on: trayTab === t.k }"
                  :disabled="!settings.tray.on"
                  @click="trayTab = t.k"
                >
                  {{ t.label }}
                </button>
              </div>
              <p class="hint">测试功能，可能出现问题。</p>

              <transition name="lk" mode="out-in">
                <div :key="trayTab" class="lkpane">
                  <template v-if="trayTab === 'general'">
                    <Collapse :show="settings.tray.on">
                    <div class="set-card">
                      <div class="row">
                        <span class="lbl">显示屏幕</span>
                        <div class="seg grow">
                          <button
                            :class="{ on: settings.tray.monitor === 'primary' }"
                            @click="settings.tray.monitor = 'primary'"
                          >
                            主屏
                          </button>
                          <button
                            :class="{ on: settings.tray.monitor === 'board' }"
                            @click="settings.tray.monitor = 'board'"
                          >
                            词板所在屏
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>
                      <!-- 两个并列开关用 .swrow（两列，和「锁定词板 / 总在最前」同一套空隙） -->
                      <div class="swrow">
                        <label class="switch">
                          <span>无播放时关闭</span>
                          <input v-model="settings.tray.hideIdle" type="checkbox" />
                          <i></i>
                        </label>
                        <div class="paircell">
                          <label class="switch">
                            <span>暂停后隐藏</span>
                            <input v-model="settings.tray.pauseHide" type="checkbox" />
                            <i></i>
                          </label>
                          <div v-if="settings.tray.pauseHide" class="numgrp">
                            <span class="lbl auto">延迟</span>
                            <input
                              class="num"
                              type="number"
                              min="1"
                              max="3600"
                              :value="trayDelayDraft"
                              @input="onTrayDelayInput"
                              @change="onTrayDelayChange"
                            />
                            <span class="val unit">秒</span>
                          </div>
                        </div>
                      </div>
                    </div>
                    </Collapse>
                  </template>

                  <template v-else-if="trayTab === 'place'">
                    <div class="set-card">
                    <h3>摆放</h3>
                    <div class="swrow single">
                      <label class="switch">
                        <span>自动避让任务栏图标</span>
                        <input v-model="settings.tray.autoAvoid" type="checkbox" />
                        <i></i>
                      </label>
                    </div>
                    <div class="row">
                      <span class="lbl">摆放位置</span>
                      <div class="seg grow">
                        <button
                          v-for="p in TRAY_POS"
                          :key="p.k"
                          :class="{ on: settings.tray.position === p.k }"
                          @click="settings.tray.position = p.k"
                        >
                          {{ p.label }}
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div class="row">
                      <span class="lbl">文本对齐</span>
                      <div class="seg grow">
                        <button
                          v-for="p in TRAY_POS"
                          :key="p.k"
                          :class="{ on: settings.tray.align === p.k }"
                          @click="settings.tray.align = p.k"
                        >
                          {{ p.label }}
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <p class="hint">
                      避让开着时「摆放位置」是倾向：先在那一带附近找空档，实在没有才退回那一段。
                    </p>
                    </div>

                    <div class="set-card">
                    <h3>尺寸</h3>
                    <div class="cols">
                      <div class="row">
                        <span class="lbl">最大宽度</span>
                        <RangeNum
                          v-model="settings.tray.maxWidth"
                          :min="200"
                          :max="800"
                          :step="20"
                          unit="px"
                        />
                      </div>
                      <div class="row">
                        <span class="lbl">水平微调</span>
                        <RangeNum
                          v-model="settings.tray.offsetX"
                          :min="-200"
                          :max="200"
                          :step="2"
                          unit="px"
                        />
                      </div>
                    </div>
                    <div class="cols">
                      <div class="row">
                        <span class="lbl">左右留白</span>
                        <RangeNum
                          v-model="settings.tray.padX"
                          :min="0"
                          :max="80"
                          :step="2"
                          unit="px"
                        />
                      </div>
                      <div class="row">
                        <span class="lbl">最小宽度</span>
                        <RangeNum
                          v-model="settings.tray.minWidth"
                          :min="60"
                          :max="400"
                          :step="10"
                          unit="px"
                        />
                      </div>
                    </div>
                    <div class="row">
                      <span class="lbl">重新识别</span>
                      <div class="grow"></div>
                      <button class="mini" @click="retryTray">立即识别一次</button>
                    </div>
                    <p class="hint">建议打开「显示底色」开关后再调整相关设置。</p>
                    </div>
                  </template>

                  <template v-else>
                    <div class="set-card">
                    <h3>字体</h3>
                    <div class="row">
                      <span class="lbl">字体</span>
                      <FontSelect
                        v-model="settings.tray.fontFamily"
                        :fonts="fonts"
                        :curated="CURATED"
                      />
                      <span class="val"></span>
                    </div>
                    <div class="cols">
                      <div class="row">
                        <span class="lbl">字号</span>
                        <RangeNum
                          v-model="settings.tray.fontSize"
                          :min="10"
                          :max="24"
                          :step="1"
                          unit="px"
                        />
                      </div>
                      <div class="row">
                        <span class="lbl">字重</span>
                        <RangeNum
                          v-model="settings.tray.fontWeight"
                          :min="300"
                          :max="900"
                          :step="100"
                        />
                      </div>
                    </div>

                    </div>
                    <div class="set-card">
                    <h3>颜色</h3>
                    <div class="row">
                      <span class="lbl">字色</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.colorMode === 'fixed' }"
                          @click="settings.tray.colorMode = 'fixed'"
                        >
                          单色
                        </button>
                        <button
                          :class="{ on: settings.tray.colorMode === 'cover' }"
                          @click="settings.tray.colorMode = 'cover'"
                        >
                          封面取色
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div v-if="settings.tray.colorMode === 'fixed'" class="row">
                      <span class="lbl"></span>
                      <label class="color">
                        <input
                          type="color"
                          :value="settings.tray.color"
                          @input="settings.tray.color = ($event.target as HTMLInputElement).value"
                        />
                        <em>{{ settings.tray.color }}</em>
                      </label>
                      <span class="val"></span>
                    </div>

                    <div class="row">
                      <span class="lbl">底色</span>
                      <label class="switch">
                        <span>显示底色</span>
                        <input
                          type="checkbox"
                          :checked="settings.tray.backdrop"
                          @change="
                            settings.tray.backdrop = ($event.target as HTMLInputElement).checked
                          "
                        />
                        <i></i>
                      </label>
                      <label class="color" :class="{ off: !settings.tray.backdrop }">
                        <input
                          type="color"
                          :value="settings.tray.backdropColor"
                          :disabled="!settings.tray.backdrop"
                          @input="
                            settings.tray.backdropColor = ($event.target as HTMLInputElement).value
                          "
                        />
                        <em>{{ settings.tray.backdropColor }}</em>
                      </label>
                      <span class="val"></span>
                    </div>
                    <!-- 底色开启后才出现的两项：并成一行（左：不透明度，右：仅悬停显示） -->
                    <div v-if="settings.tray.backdrop" class="backdrop-extra">
                      <div class="row">
                        <span class="lbl">不透明度</span>
                        <RangeNum
                          v-model="settings.tray.backdropOpacity"
                          :min="0"
                          :max="1"
                          :step="0.01"
                          :decimals="2"
                        />
                      </div>
                      <div class="row">
                        <label class="switch">
                          <span>仅悬停时显示底色</span>
                          <input
                            type="checkbox"
                            :checked="settings.tray.backdropHover"
                            @change="
                              settings.tray.backdropHover = ($event.target as HTMLInputElement)
                                .checked
                            "
                          />
                          <i></i>
                        </label>
                        <span class="val"></span>
                      </div>
                    </div>

                    </div>
                    <div class="set-card">
                    <h3>显示内容</h3>
                    <div class="row">
                      <span class="lbl">歌词行数</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.lines === 'single' }"
                          @click="settings.tray.lines = 'single'"
                        >
                          单行
                        </button>
                        <button
                          :class="{ on: settings.tray.lines === 'double' }"
                          @click="settings.tray.lines = 'double'"
                        >
                          双行
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div v-if="settings.tray.lines === 'double'" class="swrow single">
                      <label class="switch">
                        <span>第二行优先显示翻译</span>
                        <input v-model="settings.tray.transSecond" type="checkbox" />
                        <i></i>
                      </label>
                    </div>
                    <div class="row">
                      <span class="lbl">显示部件</span>
                      <div class="grow partchips">
                        <button
                          class="chipbtn"
                          :class="{ on: settings.tray.cover }"
                          @click="settings.tray.cover = !settings.tray.cover"
                        >
                          封面
                        </button>
                        <button
                          class="chipbtn"
                          :class="{ on: settings.tray.showLyric }"
                          @click="settings.tray.showLyric = !settings.tray.showLyric"
                        >
                          歌词
                        </button>
                        <button
                          class="chipbtn"
                          :class="{ on: settings.tray.showTitle }"
                          @click="settings.tray.showTitle = !settings.tray.showTitle"
                        >
                          歌名
                        </button>
                        <button
                          class="chipbtn"
                          :class="{ on: settings.tray.showArtist }"
                          @click="settings.tray.showArtist = !settings.tray.showArtist"
                        >
                          歌手
                        </button>
                        <button
                          class="chipbtn"
                          :class="{ on: settings.tray.media }"
                          @click="settings.tray.media = !settings.tray.media"
                        >
                          控件
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div v-if="settings.tray.showTitle || settings.tray.showArtist" class="row">
                      <span class="lbl">歌名歌手</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.infoPos === 'auto' }"
                          @click="settings.tray.infoPos = 'auto'"
                        >
                          靠近歌词
                        </button>
                        <button
                          :class="{ on: settings.tray.infoPos === 'left' }"
                          @click="settings.tray.infoPos = 'left'"
                        >
                          左
                        </button>
                        <button
                          :class="{ on: settings.tray.infoPos === 'right' }"
                          @click="settings.tray.infoPos = 'right'"
                        >
                          右
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div v-if="settings.tray.cover" class="row">
                      <span class="lbl">封面位置</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.coverSide === 'left' }"
                          @click="settings.tray.coverSide = 'left'"
                        >
                          左
                        </button>
                        <button
                          :class="{ on: settings.tray.coverSide === 'right' }"
                          @click="settings.tray.coverSide = 'right'"
                        >
                          右
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div class="row">
                      <span class="lbl">没有歌词时</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.noLyric === 'hide' }"
                          @click="settings.tray.noLyric = 'hide'"
                        >
                          隐藏
                        </button>
                        <button
                          :class="{ on: settings.tray.noLyric === 'title' }"
                          @click="settings.tray.noLyric = 'title'"
                        >
                          只显示歌名
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>

                    </div>
                    <div class="set-card">
                    <h3>排版</h3>
                    <div class="row">
                      <span class="lbl">超长处理</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.scroll === 'scroll' }"
                          @click="settings.tray.scroll = 'scroll'"
                        >
                          滚动
                        </button>
                        <button
                          :class="{ on: settings.tray.scroll === 'ellipsis' }"
                          @click="settings.tray.scroll = 'ellipsis'"
                        >
                          省略
                        </button>
                        <button
                          :class="{ on: settings.tray.scroll === 'shrink' }"
                          @click="settings.tray.scroll = 'shrink'"
                        >
                          缩小
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <div class="row">
                      <span class="lbl">换句动画</span>
                      <div class="seg grow">
                        <button
                          :class="{ on: settings.tray.anim === 'fade' }"
                          @click="settings.tray.anim = 'fade'"
                        >
                          淡入
                        </button>
                        <button
                          :class="{ on: settings.tray.anim === 'slide' }"
                          @click="settings.tray.anim = 'slide'"
                        >
                          滑动
                        </button>
                        <button
                          :class="{ on: settings.tray.anim === 'none' }"
                          @click="settings.tray.anim = 'none'"
                        >
                          无
                        </button>
                      </div>
                      <span class="val"></span>
                    </div>
                    <Collapse :show="settings.tray.anim === 'slide'">
                      <div class="row">
                        <span class="lbl">滑动方向</span>
                        <div class="seg grow">
                          <button
                            v-for="d in TRAY_DIRS"
                            :key="d.k"
                            :class="{ on: settings.tray.animDir === d.k }"
                            @click="settings.tray.animDir = d.k"
                          >
                            {{ d.label }}
                          </button>
                        </div>
                        <span class="val"></span>
                      </div>
                      <p class="hint">「向上」= 新的一句从下面推上来。</p>
                    </Collapse>
                    </div>
                  </template>
                </div>
              </transition>
            </section>

            <!-- ---------------------------------------------------- 关于 -->
            <section v-show="tab === 'about'">
              <div class="about-head">
                <img src="/icon.svg" alt="" class="about-logo" />
                <div class="about-title">
                  <div class="about-name">
                    LyricsFloat
                    <span class="about-ver">{{ version ? `v${version}` : '—' }}</span>
                  </div>
                </div>
              </div>

              <h3>版本</h3>
              <div class="row">
                <span class="lbl">当前版本</span>
                <div class="grow muted mono">{{ version || '—' }}</div>
                <button class="mini" :disabled="checking || !repoUrl" @click="doCheckUpdate">
                  {{ checking ? '检查中…' : '检查更新' }}
                </button>
              </div>
              <p v-if="updateState.text" class="hint" :class="`up-${updateState.kind}`">
                {{ updateState.text }}
              </p>
              <!--
                已下载完成：这一块不看 updateState —— 用户上次下好没重启就关了设置页，
                重开时没有"发现新版本"的上下文，但文件还在，仍然要能把更新装上。
              -->
              <template v-if="dlState === 'ready'">
                <div class="update-actions">
                  <button class="primary" @click="doApplyUpdate">立即重启</button>
                </div>
                <p class="hint">已下载完成，重启后自动替换。不想现在重启就关掉设置页，下次打开还能继续装。</p>
              </template>
              <!-- 发现新版本：先下载，下载完再让用户决定什么时候重启 -->
              <template v-else-if="updateState.kind === 'new'">
                <div v-if="dlState === 'idle'" class="update-actions">
                  <button class="primary" @click="doDownloadUpdate">下载更新</button>
                  <button class="mini" @click="openLink(updateState.url || repoUrl)">
                    浏览器下载（GitHub）
                  </button>
                  <button class="mini" @click="openLink(PAN_URL)">浏览器下载（网盘）</button>
                </div>
                <div v-else class="update-actions">
                  <div class="dlbar"><i :style="{ width: `${dlProgress.percent}%` }"></i></div>
                  <span class="muted dlpct">{{ dlText }}</span>
                  <button class="mini" :disabled="dlState === 'canceling'" @click="doCancelDownload">
                    {{ dlState === 'canceling' ? '取消中…' : '取消' }}
                  </button>
                </div>
              </template>
              <div v-else-if="updateState.url" class="update-actions">
                <button class="primary" @click="openLink(updateState.url)">前往下载</button>
              </div>
              <p v-if="dlError" class="hint up-error">下载失败：{{ dlError }}</p>
              <div v-if="notesHtml" class="notesblock">
                <div class="noteshead">{{ notesTitle }}</div>
                <!-- eslint-disable-next-line vue/no-v-html -- renderNotes 已先转义 HTML -->
                <div class="notes" v-html="notesHtml"></div>
              </div>
              <p v-else-if="updateState.kind === 'latest' || updateState.kind === 'new'" class="hint">
                这个版本没有填写更新说明。
              </p>
              <p v-if="!repoUrl" class="hint">仓库还没发布，暂时无法检查更新。</p>

              <h3>项目</h3>
              <div class="row">
                <span class="lbl">仓库</span>
                <div class="grow muted mono" :title="repoUrl">{{ repoUrl || '待发布' }}</div>
                <button v-if="repoUrl" class="mini" @click="openLink(repoUrl)">打开</button>
              </div>
              <div class="row">
                <span class="lbl">作者</span>
                <div class="grow muted">{{ ABOUT.author }}</div>
              </div>

              <h3>使用与数据</h3>
              <p class="hint">设置只存在本机，不上传任何使用数据。</p>
            </section>
            </div>
          </transition>
        </div>
      </div>
    </div>

    <transition name="toast">
      <div v-if="toast" class="toast">{{ toast }}</div>
    </transition>

    <!-- 置灰开关的气泡：跟着元素定位，不受容器裁切影响 -->
    <div
      v-if="tip"
      class="tipbox"
      :class="tip.side"
      :style="
        tip.side === 'left'
          ? { right: tip.x + 'px', top: tip.y + 'px' }
          : { left: tip.x + 'px', top: tip.y + 'px' }
      "
    >
      {{ tip.text }}
    </div>

    <!-- 自定义在线词源：添加 / 编辑弹窗 -->
    <CustomSourceForm
      v-if="csOpen"
      :initial="csForm"
      :song-title="runtime.trackTitle"
      :song-artist="runtime.trackArtist"
      :song-duration="runtime.duration"
      @close="closeCustomForm"
      @save="saveCustom"
    />

    <!-- 网易云增强：安装风险确认 -->
    <div v-if="ncmModal === 'risk'" class="upmodal-mask" @click.self="closeNcmModal">
      <div class="upmodal ncm-modal">
        <p class="upmodal-title">下载安装网易云增强插件</p>
        <div class="ncm-warn">
          <p>确认后会从 GitHub 下载插件包到本软件数据目录，校验通过后自动放入 BetterNCM 的插件目录（下载的临时文件会随即删除）。</p>
          <p>本功能依赖第三方插件框架 BetterNCM 向网易云客户端注入脚本，属于非官方修改：</p>
          <p>· 可能导致网易云客户端崩溃、升级后插件失效，或被安全软件误报；</p>
          <p>· 不保证账号安全；</p>
          <p>· 因使用产生的问题请勿向网易云官方反馈；</p>
          <p>· 插件只在本地与本软件通信，不修改音频与账号数据，也不会联网上传。</p>
        </div>
        <div class="upmodal-actions">
          <button type="button" @click="closeNcmModal">不安装</button>
          <button
            type="button"
            class="primary"
            :disabled="ncmCountdown > 0"
            @click="confirmNcmInstall"
          >
            {{ ncmCountdown > 0 ? `我已知晓，继续下载（${ncmCountdown}s）` : '我已知晓，继续下载' }}
          </button>
        </div>
      </div>
    </div>

    <!-- 网易云增强：定位插件位置（不自动删除文件） -->
    <div v-if="ncmModal === 'locate'" class="upmodal-mask" @click.self="closeNcmModal">
      <div class="upmodal ncm-modal">
        <p class="upmodal-title">定位到插件位置</p>
        <p class="upmodal-text">
          应用不会自动删除插件文件。将打开资源管理器并选中插件目录，由你自行删除；删除后请重启网易云音乐，下次启动 LyricsFloat 时会自动清理增强设置。
        </p>
        <div class="upmodal-actions">
          <button type="button" @click="closeNcmModal">取消</button>
          <button type="button" class="primary" @click="confirmNcmLocate">打开所在位置</button>
        </div>
      </div>
    </div>

  </div>
</template>

<style scoped>
.win {
  /* 主题强调色（默认蓝；新年模式下整套换成红金） */
  --acc-rgb: 127, 212, 255;
  --acc-bright: #cfeeff;
  --acc-text: #a6e3ff;
  --acc-soft: rgba(166, 227, 255, 0.9);
  position: relative;
  /* 从托盘唤出 / 关掉时的出入场。窗口是 hide/show 而不是销毁，
     挂载钩子只跑一次，所以动画由 class 触发 */
  transform-origin: 50% 42%;
  width: 100vw;
  height: 100vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  /* 不透底：窗口本身是透明窗口，留一点透明度会让背后的窗口文字透上来 */
  background: #121317;
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.09);
  color: rgba(255, 255, 255, 0.88);
}

.titlebar {
  height: 44px;
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 8px 0 14px;
  background: rgba(255, 255, 255, 0.035);
  box-shadow: inset 0 -1px 0 rgba(255, 255, 255, 0.06);
}

.brand {
  display: flex;
  align-items: center;
  gap: 9px;
  font-size: 12.5px;
  color: rgba(255, 255, 255, 0.72);
}

.logo {
  width: 18px;
  height: 18px;
}

.wctl {
  display: flex;
  gap: 2px;
}

.wctl button {
  width: 34px;
  height: 28px;
  display: grid;
  place-items: center;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: rgba(255, 255, 255, 0.6);
  cursor: pointer;
}

.wctl button:hover {
  background: rgba(255, 255, 255, 0.09);
  color: #fff;
}

.wctl button.close:hover {
  background: #c0392b;
  color: #fff;
}

.wctl svg {
  width: 14px;
  height: 14px;
}

.main {
  flex: 1;
  display: flex;
  min-height: 0;
}

.nav {
  width: 132px;
  flex: none;
  padding: 12px 10px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  background: rgba(255, 255, 255, 0.02);
  box-shadow: inset -1px 0 0 rgba(255, 255, 255, 0.06);
}

.nav button {
  height: 32px;
  padding: 0 8px;
  /* BETA 角标必须和名字同一行：换行会把整行高度撑开、和邻居错开 */
  white-space: nowrap;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: rgba(255, 255, 255, 0.6);
  font-size: 12.5px;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  transition: all 130ms ease;
}

.nav button:hover {
  background: rgba(255, 255, 255, 0.06);
  color: #fff;
}

.nav button.on {
  /* 高亮底色由 glide 指示块画（见 core/glide.ts），这里只负责文字颜色过渡 */
  background: transparent;
  color: var(--acc-text);
}

.nav > button,
.seg > button,
.chips > .chip {
  position: relative;
  z-index: 1;
}

.glide-skip {
  position: static;
}

.nav-spacer {
  flex: 1;
}

.now {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 8px 8px 2px;
  min-width: 0;
}

.dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: rgba(255, 255, 255, 0.24);
  flex: none;
}

.dot.live {
  background: #6ee7a8;
  box-shadow: 0 0 8px rgba(110, 231, 168, 0.8);
}

.now-text {
  font-size: 10.5px;
  line-height: 1.4;
  color: rgba(255, 255, 255, 0.34);
  overflow: hidden;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
}

.body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
}

/* 预览条固定在顶部：调任何参数都能立刻在同一视野里看到结果 */
.preview {
  flex: none;
  position: relative;
  padding: 16px 22px 14px;
  box-shadow: inset 0 -1px 0 rgba(255, 255, 255, 0.06);
  background: rgba(14, 15, 19, 0.6);
}

.paper {
  position: relative;
  height: 112px;
  overflow: hidden;
  transition: height 180ms ease;
}

.glasslayer {
  position: absolute;
  inset: 0;
}

.scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  /* 永远给滚动条留一条位置：某些页（内容短）没有滚动条，另一些有，
     不留位置的话一切页签整页内容会左右横跳 9px（用户看到的"开关向右跳一段"）。 */
  scrollbar-gutter: stable;
  padding: 4px 26px 30px;
}

.scroll::-webkit-scrollbar {
  width: 9px;
}

.scroll::-webkit-scrollbar-thumb {
  background: rgba(255, 255, 255, 0.13);
  border-radius: 5px;
}

/* 分组标题：比正文（12.5px）大一号并加粗，扫视时一眼分开各段 */
h3 {
  font-size: 13.5px;
  font-weight: 600;
  letter-spacing: 0.01em;
  color: rgba(255, 255, 255, 0.74);
  margin: 24px 0 12px;
}

section > h3:first-child {
  margin-top: 8px;
}

.row {
  display: flex;
  align-items: center;
  gap: 12px;
  min-height: 30px;
  margin-bottom: 10px;
}

.row.faded {
  opacity: 0.45;
}

/* 行内的小标签（"延迟 3 秒"这种）：不占那一列 78px 的宽度 */
.lbl.auto {
  width: auto;
}

/* 开关放进 .row 时不要被拉伸 */
.row > .switch {
  flex: none;
}

.lbl {
  width: 78px;
  flex: none;
  font-size: 12.5px;
  color: rgba(255, 255, 255, 0.62);
}

.grow {
  flex: 1;
  min-width: 0;
}

.muted {
  font-size: 12px;
  color: rgba(255, 255, 255, 0.44);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 歌词源：纯标记，不是按钮 —— 不做 hover，也不给可点的暗示 */
.srcbadge {
  display: inline-block;
  padding: 1px 8px;
  border-radius: 5px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.05);
  font-size: 11.5px;
  line-height: 1.6;
  color: rgba(255, 255, 255, 0.6);
}

/* 拖动中：整页别跟着选中文字，光标保持一致 */
:global(body.src-dragging) {
  user-select: none;
  cursor: grabbing;
}

.txt {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.82);
  font-family: inherit;
  font-size: 12px;
  outline: none;
}

.txt::placeholder {
  color: rgba(255, 255, 255, 0.26);
}

.txt:focus {
  border-color: rgba(var(--acc-rgb), 0.45);
}

.dlbox {
  margin: 2px 0 8px;
  border: 1px solid rgba(255, 255, 255, 0.07);
  border-radius: 7px;
  /* 与候选列表一致：固定 10 行，超出框内滚动 */
  max-height: calc(28px * 10 + 2px);
  overflow-y: auto;
  overflow-x: hidden;
}

.dlrow {
  display: grid;
  grid-template-columns: 50px minmax(0, 1.5fr) minmax(0, 1fr) 46px 44px;
  gap: 8px;
  align-items: center;
  height: 28px;
  box-sizing: border-box;
  padding: 0 9px;
  font-size: 11.5px;
  color: rgba(255, 255, 255, 0.54);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}

.dlrow:first-child {
  box-shadow: none;
}

.dlrow:hover {
  background: rgba(255, 255, 255, 0.04);
}

.dname,
.dart {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dname {
  color: rgba(255, 255, 255, 0.8);
}

.dlbtn {
  height: 22px;
  padding: 0 6px;
  border-radius: 5px;
  border: 1px solid rgba(var(--acc-rgb), 0.28);
  background: rgba(var(--acc-rgb), 0.1);
  color: #bfe9ff;
  font-family: inherit;
  font-size: 11px;
  cursor: pointer;
}

.dlbtn:hover {
  background: rgba(var(--acc-rgb), 0.2);
}

.dlbtn:disabled {
  opacity: 0.4;
  cursor: default;
}

/* 歌词源列表：一行一个，拖动排序；上面优先 */
.srclist {
  margin: 8px 0 0;
  border: 1px solid rgba(255, 255, 255, 0.07);
  border-radius: 7px;
  overflow: hidden;
}

.srclist.off {
  opacity: 0.4;
  pointer-events: none;
}

.srcrow {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 9px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.72);
  cursor: grab;
  user-select: none;
  position: relative;
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}

/* 拖动中：被拿起的那行变淡，插入位置画一条线 */
.srcrow.drag-src {
  opacity: 0.4;
  cursor: grabbing;
}

.srcrow.drop-before::before,
.srcrow.drop-after::after {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  height: 2px;
  background: rgb(var(--acc-rgb));
  z-index: 2;
}

.srcrow.drop-before::before {
  top: -1px;
}

.srcrow.drop-after::after {
  bottom: -1px;
}

.srcrow .grab {
  cursor: grab;
}

.srcrow:first-child {
  box-shadow: none;
}

.srcrow:hover {
  background: rgba(255, 255, 255, 0.04);
}

.srcrow.dim {
  color: rgba(255, 255, 255, 0.38);
}

.srcrow .grab {
  width: 14px;
  flex: none;
  color: rgba(255, 255, 255, 0.26);
  letter-spacing: -2px;
  user-select: none;
}

.srcrow .sname {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.srcrow .skind {
  flex: none;
  font-size: 10.5px;
  color: rgba(255, 255, 255, 0.3);
}

.srcadd {
  margin-top: 8px;
}

/* 列表里的迷你开关 */
.tinyswitch {
  position: relative;
  flex: none;
  width: 30px;
  height: 17px;
  cursor: pointer;
}

.tinyswitch input {
  position: absolute;
  opacity: 0;
  width: 0;
  height: 0;
}

.tinyswitch i {
  position: absolute;
  inset: 0;
  border-radius: 9px;
  background: rgba(255, 255, 255, 0.12);
  transition: background 140ms ease;
}

.tinyswitch i::after {
  content: '';
  position: absolute;
  top: 2px;
  left: 2px;
  width: 13px;
  height: 13px;
  border-radius: 50%;
  background: rgba(255, 255, 255, 0.72);
  transition: transform 140ms ease;
}

.tinyswitch input:checked + i {
  background: rgba(var(--acc-rgb), 0.42);
}

.tinyswitch input:checked + i::after {
  transform: translateX(13px);
  background: #dff4ff;
}

.rowdel {
  flex: none;
  padding: 0;
  border: none;
  background: none;
  font-family: inherit;
  font-size: 11px;
  color: rgba(255, 128, 128, 0.7);
  cursor: pointer;
}

.rowdel:hover {
  color: #ff9d9d;
}

.candbox {
  margin: 8px 0 4px;
  border: 1px solid rgba(255, 255, 255, 0.07);
  border-radius: 7px;
  /* 固定 10 行，超出框内滚动（滚轮由 v-box-scroll 控制）
     行高 28px 是 .cand 的固定高度，见下面 */
  max-height: calc(28px * 10 + 2px);
  overflow-y: auto;
  overflow-x: hidden;
}

.candbox::-webkit-scrollbar,
.dlbox::-webkit-scrollbar {
  width: 6px;
}

.candbox::-webkit-scrollbar-thumb,
.dlbox::-webkit-scrollbar-thumb {
  border-radius: 3px;
  background: rgba(255, 255, 255, 0.16);
}

.candbox::-webkit-scrollbar-thumb:hover,
.dlbox::-webkit-scrollbar-thumb:hover {
  background: rgba(255, 255, 255, 0.28);
}

.cand {
  display: grid;
  grid-template-columns: 50px minmax(0, 1.5fr) minmax(0, 1fr) 46px 48px;
  gap: 8px;
  align-items: center;
  height: 28px;
  box-sizing: border-box;
  padding: 0 9px;
  font-size: 11.5px;
  line-height: 1.5;
  color: rgba(255, 255, 255, 0.54);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
  cursor: pointer;
  transition: background 120ms ease;
  position: relative;
}

.cand:hover {
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.78);
}

/* 选中（自动选中的、手动点中的都算）：一层底色 + 一条左侧竖线，只画一次 */
.cand.sel {
  background: rgba(var(--acc-rgb), 0.1);
  color: rgba(255, 255, 255, 0.9);
}

.cand.sel::before {
  content: '';
  position: absolute;
  left: 0;
  top: 0;
  bottom: 0;
  width: 2px;
  background: rgb(var(--acc-rgb));
}

.cand:first-child {
  box-shadow: none;
}

.csrc {
  color: rgba(255, 255, 255, 0.38);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cand.cur .csrc {
  color: rgb(var(--acc-rgb));
}

.cname,
.cart {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cdur,
.ctag {
  text-align: right;
  font-variant-numeric: tabular-nums;
}

.ctag.off {
  color: rgba(255, 255, 255, 0.26);
}

.path {
  font-size: 11.5px;
  color: rgba(255, 255, 255, 0.5);
  direction: rtl;
  text-align: left;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 作为整页第一行时不能再往上贴：负 margin 会把它顶出可视区，看着像被裁掉半行 */
.hint:first-child {
  margin-top: 0;
}

.hint {
  /* 往上贴、往下让：提示属于它上面那一组，别看着像下一行的抬头 */
  margin: -6px 0 14px;
  font-size: 11.5px;
  line-height: 1.65;
  color: rgba(255, 255, 255, 0.34);
}

.mini {
  height: 24px;
  padding: 0 10px;
  flex: none;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.66);
  font-size: 11.5px;
  font-family: inherit;
  cursor: pointer;
}

.mini:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.mini:disabled {
  opacity: 0.4;
  cursor: default;
}

/* 播放器选择：名字长短不齐，用可以换行的 chip 而不是等宽分段按钮 */
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  padding: 2px 0;
}

.chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 12px;
  border-radius: 7px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.6);
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  transition:
    color 150ms ease,
    border-color 150ms ease,
    background 150ms ease;
}

.chip:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.chip.on {
  /* 选中底色/描边由 glide 指示块画，这里只保留文字颜色 */
  border-color: transparent;
  background: transparent;
  color: var(--acc-bright);
}

.chip.on:hover {
  background: transparent;
  color: var(--acc-bright);
}

/* 三级页签（歌词来源的「播放与歌词 / 词源管理」、歌词下载的「当前播放 / 手动搜索」）：
   纯文字 + 下划线指示条。二级页签是带底槽的分段控件，三级再用同一种胶囊就会混成一片。 */
.chips.lv3 {
  gap: 0;
  margin: 0 0 14px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
}

.lv3 .chip {
  position: relative;
  height: 30px;
  padding: 0 1px;
  margin-right: 20px;
  border: none;
  border-radius: 0;
  background: transparent;
  color: rgba(255, 255, 255, 0.5);
  font-size: 12.5px;
}

.lv3 .chip:hover {
  background: transparent;
  color: #fff;
}

.lv3 .chip.on {
  background: transparent;
  color: var(--acc-bright);
}

/* 三级页签的下划线由 glide 指示块画（滑到新位置），不再用单个按钮的 ::after */

/* 媒体控件四个部件：一行放完，点击即切，不占第二行 */
.partchips {  display: flex;
  flex-wrap: nowrap;
  gap: 6px;
}

.chipbtn {
  flex: 1;
  min-width: 0;
  height: 26px;
  padding: 0 4px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.045);
  color: rgba(255, 255, 255, 0.5);
  font-size: 11.5px;
  font-family: inherit;
  white-space: nowrap;
  cursor: pointer;
  transition:
    background 120ms ease,
    color 120ms ease,
    border-color 120ms ease;
}

.chipbtn:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.chipbtn.on {
  border-color: rgba(var(--acc-rgb), 0.48);
  background: rgba(var(--acc-rgb), 0.16);
  color: var(--acc-text);
}

/* 手填的秒数：只占一小格，别像滑块那样拉满 */
.num {
  width: 68px;
  height: 26px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.82);
  font-family: inherit;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  text-align: center;
  outline: none;
}

.num:focus {
  border-color: rgba(var(--acc-rgb), 0.5);
}

.chip-dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: #6ee7a8;
  flex: none;
}

/* 锁定了播放器之后来源不可改：整排压暗且不吃点击 */
.chips.off {
  opacity: 0.4;
  pointer-events: none;
}

.chip:disabled {
  cursor: default;
}

/* ------------------------------------------------------------- 关于页 */

.about-head {
  display: flex;
  align-items: center;
  gap: 14px;
  margin: 10px 0 4px;
}

.about-logo {
  width: 44px;
  height: 44px;
  flex: none;
}

.about-title {
  min-width: 0;
}

.about-name {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 16px;
  font-weight: 600;
  color: rgba(255, 255, 255, 0.92);
  letter-spacing: 0.02em;
}

.about-ver {
  font-size: 11px;
  font-weight: 400;
  color: rgba(255, 255, 255, 0.36);
  font-variant-numeric: tabular-nums;
}

/* 检查结果要能一眼分出"有新版本"和"检查失败" */
.hint.up-new {
  color: #9fe3b4;
}

.hint.up-error {
  color: #ff9d9d;
}

.update-actions {
  display: flex;
  align-items: center;
  /* 三个按钮在窄窗口里要能换行，挤在一起就会压到下面的文字 */
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 4px;
}

/* 按钮行后面的说明/报错：不能沿用 .hint 的上提负边距，否则贴着按钮显得重叠 */
.update-actions + .hint,
.update-actions + p.hint {
  margin-top: 9px;
  margin-bottom: 12px;
}

/* 次要按钮跟主按钮同高：一行里两个不同高度的按钮看着像没对齐 */
.update-actions .mini {
  height: 30px;
  padding: 0 13px;
  border-radius: 7px;
  font-size: 12px;
}

/* 下载进度：细长条 + 右边百分比文字，不抢按钮的位置 */
.dlbar {
  flex: 1;
  height: 4px;
  border-radius: 2px;
  background: rgba(255, 255, 255, 0.12);
  overflow: hidden;
}

.dlbar i {
  display: block;
  height: 100%;
  background: rgba(var(--acc-rgb), 0.8);
  transition: width 160ms linear;
}

.dlpct {
  flex: none;
}

/* 页签上的 BETA 角标 */
.betatag {
  margin-left: 5px;
  padding: 1px 4px;
  border-radius: 4px;
  background: rgba(255, 196, 102, 0.18);
  color: #ffd08a;
  font-size: 9.5px;
  font-style: normal;
  font-weight: 600;
  letter-spacing: 0.3px;
  vertical-align: 1px;
}

/* 游戏模式：标记列表 */
.gamelist {
  margin: 6px 0 10px;
  border: 1px solid rgba(255, 255, 255, 0.07);
  border-radius: 7px;
  overflow: hidden;
}

.gamerow {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 9px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.72);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}

.gamerow:first-child {
  box-shadow: none;
}

.gname {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.gcheck {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  flex: none;
  font-size: 11.5px;
  color: rgba(255, 255, 255, 0.5);
  cursor: pointer;
}

.gcheck input {
  accent-color: rgb(var(--acc-rgb));
  cursor: pointer;
}

/* Release 说明是纯文本（还带换行），别按 HTML 渲染 */
.notesblock {
  margin-top: 10px;
}

.noteshead {
  font-size: 11.5px;
  color: rgba(255, 255, 255, 0.42);
  margin-bottom: 5px;
}

.notes {
  margin: 0;
  padding: 10px 12px;
  max-height: 148px;
  overflow-y: auto;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.04);
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.06);
  font-size: 11.5px;
  line-height: 1.65;
  color: rgba(255, 255, 255, 0.64);
  word-break: break-word;
}

.notes :deep(h4) {
  margin: 8px 0 3px;
  font-size: 12px;
  font-weight: 600;
  color: rgba(255, 255, 255, 0.84);
}

.notes :deep(h4:first-child) {
  margin-top: 0;
}

.notes :deep(p) {
  margin: 3px 0;
}

.notes :deep(ul) {
  margin: 3px 0;
  padding-left: 16px;
  list-style: disc;
}

.notes :deep(li) {
  margin: 1px 0;
}

.notes :deep(strong) {
  font-weight: 600;
  color: rgba(255, 255, 255, 0.86);
}

.notes :deep(code) {
  padding: 0 4px;
  border-radius: 3px;
  background: rgba(255, 255, 255, 0.08);
  font-family: 'Cascadia Mono', Consolas, monospace;
  font-size: 11px;
}

/* 紧跟在数字框后面的单位：贴住输入框，不要按列右对齐 */
.val.unit {
  width: auto;
  text-align: left;
  padding-left: 2px;
}

.val {
  width: 46px;
  flex: none;
  text-align: right;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.4);
  font-variant-numeric: tabular-nums;
}

.range {
  flex: 1;
  -webkit-appearance: none;
  appearance: none;
  height: 3px;
  border-radius: 2px;
  background: rgba(255, 255, 255, 0.15);
  outline: none;
}

.range::-webkit-slider-thumb {
  -webkit-appearance: none;
  width: 12px;
  height: 12px;
  border-radius: 50%;
  background: #dcdcd8;
  cursor: pointer;
  border: none;
}

.seg {
  display: flex;
  gap: 4px;
}

.seg button {
  flex: 1;
  height: 26px;
  white-space: nowrap;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.045);
  color: rgba(255, 255, 255, 0.6);
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  transition:
    color 150ms ease,
    border-color 150ms ease,
    background 150ms ease;
}

/* 被媒体控件禁用的项（文本居中）和锁定时可点（悬停模式下不适用） */
.seg button:disabled {
  opacity: 0.38;
  cursor: default;
  pointer-events: none;
}

.switch.dis {
  opacity: 0.45;
}

.seg button.on {
  /* 选中底色/描边由 glide 指示块画，这里只保留文字颜色 */
  background: transparent;
  border-color: transparent;
  color: var(--acc-text);
}

/* 五个选项的分段控件（音频可视化「歌词隐藏时」）：字稍微收一点，避免「跟随进度条」折行 */
.seg.hiddenpos button {
  padding: 0 2px;
  font-size: 11px;
}

.paper-empty {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  font-size: 12.5px;
  color: rgba(255, 255, 255, 0.34);
}

.mono {
  font-variant-numeric: tabular-nums;
}

/* ------------------------------------------------- 任务栏歌词预览
   一条画出来的假任务栏：左边两个图标位、右边时钟，中间就是歌词该待的地方。
   "位置 + 最大宽度 + 对齐"三项互相牵制，只有画出来才知道摆成什么样。 */
.tbpv {
  padding: 14px 22px 12px;
}

.tbprev {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 46px;
  padding: 0 10px;
  border-radius: 7px;
  overflow: hidden;
  background: linear-gradient(#2c3138, #22262c);
  box-shadow:
    inset 0 0 0 1px rgba(255, 255, 255, 0.07),
    0 6px 18px rgba(0, 0, 0, 0.35);
}

.tbico {
  flex: none;
  width: 16px;
  height: 16px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.13);
}

.tbslot {
  display: flex;
  align-items: center;
  min-width: 0;
  height: 28px;
  padding: 0 9px;
  border-radius: 5px;
}

/* 「显示范围预览」打开时垫底色 + 一圈描边，跟真实窗口一个样子 */
.tbslot.dbg {
  background: rgba(0, 0, 0, 0.55);
  box-shadow: inset 0 0 0 1px rgba(var(--acc-rgb), 0.35);
}

/* 预览里的封面：跟真实窗口一个比例（高度七成八、圆角） */
.tbcover {
  flex: none;
  width: 20px;
  height: 20px;
  border-radius: 5px;
  margin-right: 6px;
  background: linear-gradient(135deg, rgba(255, 255, 255, 0.22), rgba(255, 255, 255, 0.08));
}

/* 歌名 / 歌手固定在最前面，淡一档 */
.tbinfo {
  flex: none;
  margin-right: 8px;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.62);
  white-space: nowrap;
}

.tbtext {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  line-height: 1.3;
}

.tbclock {
  flex: none;
  margin-left: 4px;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.6);
  font-variant-numeric: tabular-nums;
}

.tbprev-hint {
  margin: 8px 0 0;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.36);
}

/* 色块本身就是原生 color input：点它直接弹系统调色板 */
.color {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  cursor: pointer;
  flex: 1;
  min-width: 0;
}

.color input[type='color'] {
  width: 22px;
  height: 22px;
  flex: none;
  padding: 0;
  border: none;
  border-radius: 6px;
  background: none;
  cursor: pointer;
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.24);
}

.color input[type='color']::-webkit-color-swatch-wrapper {
  padding: 0;
}

.color input[type='color']::-webkit-color-swatch {
  border: none;
  border-radius: 6px;
}

/* 描边、阴影旁边的色块：只留方块，不显示色值 */
.color.sw {
  flex: none;
  width: 24px;
  gap: 0;
}

/* 背景色：色块自己画（显示实际会用到的颜色），原生 color input 透明地压在上面当点击区 */
.color.pv {
  position: relative;
}

.color.pv .pvsw {
  width: 22px;
  height: 22px;
  flex: none;
  border-radius: 6px;
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.24);
}

.color.pv input[type='color'] {
  position: absolute;
  left: 0;
  top: 50%;
  width: 22px;
  height: 22px;
  margin-top: -11px;
  opacity: 0;
}

.color em {
  font-style: normal;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.4);
  font-variant-numeric: tabular-nums;
}

/* 「从封面取色」开着时颜色由封面色决定，调色板没有意义 */
.color.off {
  opacity: 0.45;
  cursor: default;
  pointer-events: none;
}

/* 当前基础设置已经覆盖了这一项（比如早就锁上了），开关置灰 */
.switch.off {
  opacity: 0.45;
  cursor: default;
}

/* 置灰的开关：悬停时用气泡说明"为什么点不动"，省掉页脚一大段解释 */
.tipbox {
  position: fixed;
  z-index: 60;
  max-width: 240px;
  padding: 6px 9px;
  border-radius: 7px;
  background: rgba(26, 27, 32, 0.98);
  border: 1px solid rgba(255, 255, 255, 0.14);
  color: rgba(255, 255, 255, 0.78);
  font-size: 11.5px;
  line-height: 1.55;
  box-shadow: 0 10px 24px rgba(0, 0, 0, 0.5);
  pointer-events: none;
}

/* 摆在开关左侧时按中线对齐 */
.tipbox.left {
  transform: translateY(-50%);
}

/* 不透明度：开关独占一行，打开后滑块接在它右侧 */
.oprow {
  display: flex;
  align-items: center;
  gap: 14px;
  margin-bottom: 12px;
}

.oprow .opmain {
  flex: none;
  gap: 10px;
}

.opctl {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: 1;
  min-width: 0;
}

.switch {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12.5px;
  color: rgba(255, 255, 255, 0.62);
  margin-bottom: 0;
  cursor: pointer;
  position: relative;
  gap: 10px;
  /* 开关一律单行：名字长到换行会让整行高度和邻居错开 */
  white-space: nowrap;
}

.switch > span {
  overflow: hidden;
  text-overflow: ellipsis;
}

/* 二级页签：一整条分段控件（有底槽、有整体轮廓）。
   三级页签（见 .lv3）是"文字 + 下划线"，两层菜单一眼能分开。 */
.seg.subtabs {
  display: inline-flex;
  gap: 2px;
  padding: 3px;
  margin: 2px 0 16px;
  border-radius: 9px;
  background: rgba(255, 255, 255, 0.05);
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.06);
}

.seg.subtabs button {
  flex: none;
  min-width: 72px;
  height: 26px;
  padding: 0 13px;
  border: none;
  background: transparent;
}

.seg.subtabs button:hover {
  background: rgba(255, 255, 255, 0.07);
  color: #fff;
}

.seg.subtabs button.on {
  background: transparent;
  color: var(--acc-bright);
}

.seg.subtabs button.on:hover {
  background: transparent;
  color: var(--acc-bright);
}

.nav button.on:hover {
  background: transparent;
  color: var(--acc-text);
}

/* 两个短项并排。窄窗口自动退回一列，不至于把控件压成一条缝 */
.cols {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 0 18px;
}

/* 两列并排时每列更窄：收紧行内间距与数字框宽度，保证单位不被裁 */
.cols .row {
  gap: 8px;
}

.cols .rn {
  gap: 6px;
}

.cols .rn .num {
  width: 46px;
}

.cols .val {
  width: 28px;
}

@media (max-width: 760px) {
  .cols {
    grid-template-columns: 1fr;
  }
}

/* 页签切换：淡入 + 轻微位移。太快会显不出，太慢会拖沓 */
.lk-enter-active,
.lk-leave-active {
  transition:
    opacity 120ms ease,
    transform 120ms ease;
  will-change: opacity, transform;
}

.lk-enter-from {
  opacity: 0;
  transform: translateY(5px);
}

.lk-leave-to {
  opacity: 0;
  transform: translateY(-5px);
}

/* 自动/手动、当前播放/手动搜索这两处"整块换内容"的过渡。
   离场块脱离文档流，新块的高度就决定容器高度，AutoH 再把这中间的高度差
   动画掉 —— 否则两块同时占高，下面会先被顶下去再弹回来。 */
.sw-enter-active,
.sw-leave-active {
  transition: opacity 130ms ease;
}

.sw-leave-active {
  position: absolute;
  left: 0;
  right: 0;
  top: 0;
}

.sw-enter-from,
.sw-leave-to {
  opacity: 0;
}

/* 总开关那一行 */
.swrow.master {
  margin-bottom: 10px;
}

/* 二级页签整组禁用时的样子（总开关关掉） */
.seg.off {
  opacity: 0.5;
}

/* 每个标记程序一块：一行信息 + 可展开的单独设置 */
.gameblock {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}

.gameblock:first-child {
  box-shadow: none;
}

.gopts {
  padding: 4px 9px 8px;
}

/* 从开关旁边横向"长出来"的控件（滑块、色块）：高度不便展开，横着滑进来 */
.pop-enter-active,
.pop-leave-active {
  transition:
    opacity 140ms ease,
    transform 140ms ease;
}

.pop-enter-from,
.pop-leave-to {
  opacity: 0;
  transform: translateX(-7px);
}

/* 整页内容跟着换页过渡一起淡出淡入，滚动条不跟着抖。
 *
 * 注意别在 .pgpane 上常驻 will-change：整页被提成独立合成层之后，
 * 页面里 Collapse 改高度（开关带出/收起设置项）时 WebView2 会把旧 tile
 * 留着不重绘，文字就出现一层错位的影子。只在真的要过渡时提升图层。 */
.pgpane {
  will-change: auto;
}

/* 换页首帧禁用子元素过渡（见 script 里的 pgReady） */
.pgpane:not(.pg-ready) *,
.pgpane:not(.pg-ready) *::before,
.pgpane:not(.pg-ready) *::after {
  transition: none !important;
}

/* 预览条只在「词板样式」页，展开/收起时高度一起收放，内容不会被"顶"一下 */
.prev-enter-active,
.prev-leave-active {
  overflow: hidden;
  max-height: var(--ph, 340px);
  transition:
    opacity 160ms ease,
    max-height 200ms ease,
    padding 200ms ease;
}

.prev-enter-from,
.prev-leave-to {
  opacity: 0;
  max-height: 0;
  padding-top: 0;
  padding-bottom: 0;
}

.swrow {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px 26px;
  margin-bottom: 12px;
}

/* 三个开关一行（歌词样式那三个） */
.swrow.three {
  grid-template-columns: repeat(3, 1fr);
}

/* 两列开关里，右列还要跟着数值控件（延迟 N 秒）：同一列内横排，间距和 .row 一致 */
.paircell {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-width: 0;
}

.paircell .switch span {
  white-space: nowrap;
}

/* 开关右边的数值控件组：整体靠列右侧 */
.numgrp {
  display: flex;
  align-items: center;
  gap: 12px;
  flex: none;
  white-space: nowrap;
}

/* 暂停隐藏那一行：两列都带开关+秒数，收紧间距和数字框宽度免得挤 */
.pause-row {
  gap: 10px 26px;
}

.pause-row .paircell {
  gap: 8px;
  flex-wrap: nowrap;
}

.pause-row .numgrp {
  gap: 7px;
}

.pause-row .switch {
  flex: none;
}

.pause-row .switch span {
  white-space: nowrap;
}

.pause-row .num {
  width: 52px;
  padding: 0 4px;
}

/* 跟在父项后面的附加设置：缩进一点，和下一组标题拉开。
   固定两列（不跟 .cols 那样在窄窗口塌成两行），两项必须在同一行 */
.backdrop-extra {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 0 26px;
  margin: -2px 0 6px;
  padding-left: 2px;
}
.backdrop-extra .row {
  margin-bottom: 0;
}
/* 右列开关和左列对齐：标签列宽一致 */
.backdrop-extra .row > .switch {
  flex: 1;
}

/* 单独一个开关时占满整行（标签在左、开关在右），别缩在左半边 */
.swrow.single {
  grid-template-columns: 1fr;
  margin-top: 14px;
}

/* 合并原标题后的「音频可视化」开关行：保留原 h3 的上间距 */
.swrow.single.viz-master {
  margin-top: 24px;
}

/* ============================================================ 设置卡片
   歌词面板 / 任务栏歌词分组卡片：用量大停留白，降低密集感 */
.set-card {
  background: rgba(255, 255, 255, 0.022);
  border: 1px solid rgba(255, 255, 255, 0.055);
  border-radius: 12px;
  padding: 14px 16px 4px;
  margin: 0 0 16px;
}

.set-card > h3 {
  margin: 0 0 12px;
}

.set-card .row {
  min-height: 34px;
  margin-bottom: 12px;
}

.set-card .swrow.single {
  margin-top: 0;
  margin-bottom: 12px;
}

.set-card > .hint:last-child {
  margin-bottom: 10px;
}

.set-sub {
  margin-top: 14px;
  padding-top: 14px;
  border-top: 1px solid rgba(255, 255, 255, 0.05);
}

.set-sub-title {
  font-size: 11px;
  letter-spacing: 0.08em;
  color: rgba(255, 255, 255, 0.36);
  margin: 0 0 10px;
}

.switch input {
  position: absolute;
  opacity: 0;
  pointer-events: none;
}

.switch i {
  width: 34px;
  height: 19px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.14);
  position: relative;
  transition: background 160ms ease;
  flex: none;
}

.switch i::after {
  content: '';
  position: absolute;
  top: 2px;
  left: 2px;
  width: 15px;
  height: 15px;
  border-radius: 50%;
  background: #fff;
  transition: transform 160ms ease;
}

.switch input:checked + i {
  background: rgba(var(--acc-rgb), 0.62);
}

.switch input:checked + i::after {
  transform: translateX(15px);
}

.danger-zone {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 22px;
}

/* 退出单独一行放在最底下：它和"恢复默认"这类不退出进程的操作不是一回事 */
.quitrow {
  margin-top: 26px;
  padding-top: 16px;
  border-top: 1px solid rgba(255, 255, 255, 0.07);
}

.ghost,
.danger {
  height: 30px;
  padding: 0 13px;
  border-radius: 7px;
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.72);
}

.ghost:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.danger {
  border-color: rgba(255, 96, 96, 0.32);
  color: #ff9d9d;
}

.danger:hover {
  background: rgba(255, 92, 92, 0.16);
  color: #ffb3b3;
}

/* 「前往下载」这种主操作：只有它在更新提示里出现，稍微显眼一点 */
.primary {
  height: 30px;
  padding: 0 15px;
  border-radius: 7px;
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  border: 1px solid rgba(var(--acc-rgb), 0.42);
  background: rgba(var(--acc-rgb), 0.16);
  color: var(--acc-bright);
}

.primary:hover {
  background: rgba(var(--acc-rgb), 0.26);
  color: #fff;
}

/* 词板隐藏时这些分组没有意义：整组压暗并吃掉鼠标事件（防止误拖滑块） */
.dimmed {
  transition: opacity 160ms ease;
}

.dimmed.on {
  opacity: 0.32;
  pointer-events: none;
  user-select: none;
}

/* 网易云增强：状态行 / 风险弹窗 / 接管时禁用提示 */
.ncm-lines {
  margin: 2px 0 8px;
  padding: 7px 10px;
  border: 1px solid rgba(255, 255, 255, 0.07);
  border-radius: 7px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.74);
}

.ncm-line {
  display: flex;
  gap: 10px;
  line-height: 1.85;
}

.ncm-line .k {
  flex: none;
  width: 36px;
  color: rgba(255, 255, 255, 0.38);
}

.ncm-line > span:last-child {
  min-width: 0;
  word-break: break-all;
}

.ncm-path {
  font-family: Consolas, 'Cascadia Mono', monospace;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.55);
}

.ncm-modal {
  width: min(520px, calc(100vw - 48px));
  max-width: none;
}

.upmodal-title {
  margin: 0 0 10px;
  font-size: 14px;
  color: #fff;
}

.ncm-warn {
  margin: 0 0 14px;
  font-size: 12px;
  line-height: 1.75;
  color: rgba(255, 255, 255, 0.68);
}

.ncm-warn p {
  margin: 0 0 6px;
}

.ncm-warn p:last-child {
  margin-bottom: 0;
}

.ncm-takeover-tip {
  margin: 0 0 10px;
  padding: 7px 10px;
  border-radius: 7px;
  border: 1px solid rgba(var(--acc-rgb), 0.28);
  background: rgba(var(--acc-rgb), 0.08);
  font-size: 12px;
  line-height: 1.6;
  color: var(--acc-soft);
}

.ncm-disabled {
  pointer-events: none;
  opacity: 0.45;
}

/* 通用页顶部置顶的更新通知（本体 / 插件），沿用接管提示的蓝色样式 */
.upd-sticky {
  position: sticky;
  top: 0;
  z-index: 8;
  display: flex;
  flex-direction: column;
  gap: 6px;
  /* 负边距抵消 .scroll 的左右内边距（右多留 9px 覆盖滚动条），让模糊铺满整个顶部 */
  margin: -2px -35px 12px -26px;
  padding: 6px 35px 0 26px;
}

/* 整宽顶部模糊层：卡片下方一整块，底部用 mask 渐隐（多停靠点近似 ease-out），无硬边 */
.upd-sticky::before {
  content: "";
  position: absolute;
  left: 0;
  right: 0;
  top: -6px;
  bottom: -34px;
  z-index: -1;
  pointer-events: none;
  background: linear-gradient(
    to bottom,
    rgba(22, 24, 30, 0.86) 0%,
    rgba(22, 24, 30, 0.82) calc(100% - 36px),
    rgba(22, 24, 30, 0.5) calc(100% - 18px),
    rgba(22, 24, 30, 0) 100%
  );
  -webkit-backdrop-filter: blur(16px) saturate(1.15);
  backdrop-filter: blur(16px) saturate(1.15);
  -webkit-mask-image: linear-gradient(
    to bottom,
    #000 0%,
    #000 calc(100% - 36px),
    rgba(0, 0, 0, 0.55) calc(100% - 18px),
    transparent 100%
  );
  mask-image: linear-gradient(
    to bottom,
    #000 0%,
    #000 calc(100% - 36px),
    rgba(0, 0, 0, 0.55) calc(100% - 18px),
    transparent 100%
  );
}

.upd-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin: 0;
}

.upd-banner .linkbtn {
  flex: none;
}

/* 实验性设置：一行一个功能，点标题展开描述 */
.exp-tip {
  margin: -4px 0 6px;
}

.explist {
  margin: 0 0 8px;
  border-top: 1px solid rgba(255, 255, 255, 0.055);
}

.exp-switch {
  margin-bottom: 0;
}

.custom-bar {
  display: flex;
  align-items: center;
  gap: 12px;
  margin: 6px 0 8px;
}

.linkbtn {
  padding: 0;
  border: none;
  background: none;
  font-family: inherit;
  font-size: 11.5px;
  color: rgba(var(--acc-rgb), 0.78);
  cursor: pointer;
}

.linkbtn:hover {
  color: var(--acc-bright);
  text-decoration: underline;
}

.custom-list {
  margin: 0 0 4px;
  border: 1px solid rgba(255, 255, 255, 0.07);
  border-radius: 7px;
  overflow: hidden;
}

.custom-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 9px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.74);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}

.custom-row:first-child {
  box-shadow: none;
}

.custom-row .cname {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.custom-row .ckind {
  flex: none;
  font-size: 10.5px;
  color: rgba(255, 255, 255, 0.3);
}

.custom-row .rowdel {
  padding: 0 3px;
}

.upmodal-mask {
  position: fixed;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  background: rgba(10, 10, 12, 0.55);
  z-index: 40;
}

.upmodal {
  width: 340px;
  padding: 20px 22px 16px;
  border-radius: 12px;
  background: #1c1c22;
  box-shadow: 0 18px 48px rgba(0, 0, 0, 0.55), inset 0 0 0 1px rgba(255, 255, 255, 0.08);
}

.upmodal-text {
  margin: 0 0 18px;
  font-size: 13px;
  line-height: 1.65;
  color: rgba(255, 255, 255, 0.86);
}

.upmodal-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

/* 弹窗里的按钮统一成与界面一致的圆角按钮（含倒计时禁用的主按钮） */
.upmodal-actions button {
  height: 30px;
  padding: 0 15px;
  border-radius: 7px;
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  border: 1px solid rgba(255, 255, 255, 0.14);
  background: rgba(255, 255, 255, 0.06);
  color: rgba(255, 255, 255, 0.8);
}

.upmodal-actions button:hover {
  background: rgba(255, 255, 255, 0.12);
  color: #fff;
}

.upmodal-actions button.primary {
  border: 1px solid rgba(var(--acc-rgb), 0.42);
  background: rgba(var(--acc-rgb), 0.16);
  color: var(--acc-bright);
}

.upmodal-actions button.primary:hover:not(:disabled) {
  background: rgba(var(--acc-rgb), 0.26);
  color: #fff;
}

.upmodal-actions button:disabled {
  opacity: 0.45;
  cursor: default;
}

.toast {
  position: absolute;
  left: 50%;
  bottom: 26px;
  transform: translateX(-50%);
  max-width: 78%;
  padding: 9px 15px;
  border-radius: 9px;
  background: rgba(28, 30, 38, 0.97);
  box-shadow:
    0 0 0 1px rgba(255, 255, 255, 0.1),
    0 14px 32px rgba(0, 0, 0, 0.5);
  color: rgba(255, 255, 255, 0.88);
  font-size: 12px;
  line-height: 1.5;
  z-index: 950;
  word-break: break-all;
}

.toast-enter-active,
.toast-leave-active {
  transition:
    opacity 180ms ease,
    transform 180ms ease;
}

.toast-enter-from,
.toast-leave-to {
  opacity: 0;
  transform: translateX(-50%) translateY(6px);
}

/* ============================================================ 新年彩蛋
   仅设置窗口生效：主题强调色换红，顶部固定显示祝福 */
.win.season-newyear {
  --acc-rgb: 255, 98, 92;
  --acc-bright: #ffd9d2;
  --acc-text: #ffe2d9;
  --acc-soft: rgba(255, 192, 178, 0.92);
  background: linear-gradient(180deg, #1c1114 0%, #151216 55%, #121317 100%);
  box-shadow: inset 0 0 0 1px rgba(255, 120, 105, 0.22);
}

.win.season-newyear .titlebar {
  background: linear-gradient(90deg, rgba(255, 86, 80, 0.18), rgba(255, 176, 96, 0.08));
  box-shadow: inset 0 -1px 0 rgba(255, 120, 105, 0.22);
}

.win.season-newyear .nav {
  background: linear-gradient(180deg, rgba(255, 86, 80, 0.07), rgba(255, 255, 255, 0.015));
  box-shadow: inset -1px 0 0 rgba(255, 120, 105, 0.16);
}

.win.season-newyear :focus-visible {
  outline-color: rgba(var(--acc-rgb), 0.75);
}


</style>
