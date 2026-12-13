/**
 * 任务栏歌词「当前这一句」的计算。
 *
 * 任务栏那一条现在是原生的 Direct2D 窗口（见 `src-tauri/src/tray_native.rs`），
 * 里面没有 JS，所以**文本和颜色都由词板窗口算好再推过去**：这里有时钟、
 * 有歌词文档、有封面取色，算这些是现成的；放到 Rust 里再复刻一套反而是两套时钟。
 */
import { computed } from 'vue'
import { runtime, settings } from './store'

/** 简单的 32 位 FNV，用来把「曲目 + 句索引」折成一个换句标记 */
export function lineKey(track: string, idx: number): number {
  let h = 0x811c9dc5
  const s = `${track}\u{1}${idx}`
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i)
    h = Math.imul(h, 0x01000193) >>> 0
  }
  return h >>> 0
}

function hexToRgb(hex: string): [number, number, number] {
  const m = /^#?([0-9a-fA-F]{6})$/.exec(hex.trim())
  if (!m) return [255, 255, 255]
  const n = parseInt(m[1], 16)
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255]
}

/**
 * 封面色直接当字色常常太暗（任务栏本身是深色），按亮度提一档：
 * 保持色相，往白色方向混到读得清为止。
 */
function liftForReadability(hex: string): string {
  let [r, g, b] = hexToRgb(hex)
  for (let i = 0; i < 3 && (0.299 * r + 0.587 * g + 0.114 * b) / 255 < 0.62; i++) {
    r = Math.round(r + (255 - r) * 0.28)
    g = Math.round(g + (255 - g) * 0.28)
    b = Math.round(b + (255 - b) * 0.28)
  }
  return `#${[r, g, b].map((v) => v.toString(16).padStart(2, '0')).join('')}`
}

/** 当前该显示哪一句：最后一句 start <= 现在 */
export const trayIdx = computed(() => {
  const d = runtime.doc
  if (!d || !d.lines.length) return -1
  const t = runtime.time
  let i = -1
  for (let k = 0; k < d.lines.length; k++) {
    if (d.lines[k].start <= t) i = k
    else break
  }
  return i
})

/** 这一句已经挂了多久没换（间奏 / 曲末），用来淡淡地表示"现在没有新词" */
export const trayIdle = computed(() => {
  const d = runtime.doc
  const i = trayIdx.value
  if (!d || i < 0) return false
  return runtime.time - d.lines[i].start > 12000
})

/** 这一句的歌词（纯歌词，不带歌名歌手）。没有歌词时是空串。 */
export const trayText = computed(() => {
  const d = runtime.doc
  const i = trayIdx.value
  const line = d && i >= 0 && i < d.lines.length ? d.lines[i].text.trim() : ''
  const t = settings.tray
  if (!t.showLyric) return ''
  return line
})

/**
 * 歌名 / 歌手：**独立的一块**，固定在文字区开头，不跟着换句动画动。
 *
 * 以前是拼进 `trayText` 里的（`歌名 · 歌手 · 歌词`），于是每次换句整串一起淡出，
 * 歌名跟着闪；现在分开放，原生窗口那边只让歌词那一行动。
 */
export const trayTitle = computed(() => {
  const t = settings.tray
  const d = runtime.doc
  const i = trayIdx.value
  const line = d && i >= 0 && i < d.lines.length ? d.lines[i].text.trim() : ''
  // 没有歌词、「没有歌词时」选了只显示歌名：这时歌名就是主内容
  if (t.showLyric && !line && t.noLyric === 'title') return runtime.trackTitle || ''
  return t.showTitle ? runtime.trackTitle || '' : ''
})

export const trayArtist = computed(() => {
  const t = settings.tray
  const d = runtime.doc
  const i = trayIdx.value
  const line = d && i >= 0 && i < d.lines.length ? d.lines[i].text.trim() : ''
  // 没有歌词时只显示歌名，不把歌手也堆上去
  if (t.showLyric && !line && t.noLyric === 'title') return ''
  return t.showArtist ? runtime.trackArtist || '' : ''
})

/**
 * 实际画出来的那一行歌词。
 *
 * 「显示范围预览」打开时即使没歌也要画一条 —— 用户就是要看这条多宽、摆在哪。
 */
export const trayShown = computed(() => {
  if (trayText.value) return trayText.value
  if (trayTitle.value || trayArtist.value) return ''
  if (!settings.tray.debug) return ''
  const where = settings.tray.autoAvoid
    ? '自动避让'
    : `固定${settings.tray.position === 'left' ? '左' : settings.tray.position === 'right' ? '右' : '中'}`
  return `最宽 ${settings.tray.maxWidth}px · ${where}`
})

/**
 * 这一句要用的颜色，`#aarrggbb`。
 *
 * 颜色在这里定死（包括封面取色和间奏的淡化），Rust 只负责按它画，
 * 免得两边各算一遍再对不上。
 */
export const trayColor = computed(() => {
  const base =
    settings.tray.colorMode === 'cover' && runtime.coverColor
      ? liftForReadability(runtime.coverColor)
      : settings.tray.color
  const [r, g, b] = hexToRgb(base)
  // 间奏超过 12 秒还没有下一句：淡一半，别让人以为卡住了
  const a = trayIdle.value ? 0x6b : 0xff
  return `#${a.toString(16).padStart(2, '0')}${[r, g, b]
    .map((v) => v.toString(16).padStart(2, '0'))
    .join('')}`
})

/** 换句标记：曲目变了也算换句（避免两首歌同一句索引不触发动画） */
export const trayKey = computed(() =>
  lineKey(`${runtime.trackTitle}\u{2}${runtime.trackArtist}`, trayIdx.value),
)

/**
 * 双行模式的第二行：有翻译就用翻译，否则显示下一句。
 *
 * 单行模式下是空串，原生窗口那边看到空串就只画一行。
 */
export const traySecond = computed(() => {
  const t = settings.tray
  if (t.lines !== 'double') return ''
  const d = runtime.doc
  const i = trayIdx.value
  if (!d || i < 0 || i >= d.lines.length) return ''
  const cur = d.lines[i]
  if (t.transSecond && cur.trans && cur.trans.trim()) return cur.trans.trim()
  const nxt = d.lines[i + 1]
  return nxt && nxt.text ? nxt.text.trim() : ''
})
