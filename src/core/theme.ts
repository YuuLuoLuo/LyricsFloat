/**
 * 歌词字色的最终解析。
 *
 * 「单色」模式下就是用户存的那三个色值；「从封面取色」模式下要现场算：
 * 直接把封面色当字色经常和玻璃背景糊成一片（浅封面配浅背景，字直接消失），
 * 所以这里按背景亮度把它往黑或白推，保证有足够的明暗差；描边色也跟着定
 * ——浅字配黑边、深字配白边，这也是用户在设置里看到的那个色。
 *
 * 放在模块里算（而不是各组件各算一遍）：词板、设置页预览、色块显示
 * 必须完全一致，否则"设置里看着能用、词板上看不清"。
 */
import { computed } from 'vue'
import { runtime, settings } from './store'

export interface LyricColors {
  /** 当前行 */
  current: string
  /** 其余行（比当前行淡一档，但仍然要看得清） */
  other: string
  /** 逐字高亮（和当前行明显不同色） */
  highlight: string
  /** 描边色（自动跟字色反着来） */
  stroke: string
}

type RGB = [number, number, number]

/** 没有封面时的兜底色（中灰，和界面其它"取不到色"的兜底一致） */
const FALLBACK = '#9aa0a6'

function parse(hex: string): RGB {
  const m = /^#?([0-9a-fA-F]{6})$/.exec(hex.trim())
  if (!m) return [154, 160, 166]
  const n = parseInt(m[1], 16)
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255]
}

function hex(c: RGB): string {
  const part = (v: number) =>
    Math.round(Math.max(0, Math.min(255, v)))
      .toString(16)
      .padStart(2, '0')
  return `#${part(c[0])}${part(c[1])}${part(c[2])}`
}

/** 相对亮度 0~1（人眼加权，不是简单平均） */
export function luminance(c: RGB): number {
  return (0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]) / 255
}

export function lumOf(hexColor: string): number {
  return luminance(parse(hexColor))
}

function mix(a: RGB, b: RGB, t: number): RGB {
  return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

const BLACK: RGB = [0, 0, 0]
const WHITE: RGB = [255, 255, 255]

/** t > 0 变浅、t < 0 加深（-1~1） */
function shift(c: RGB, t: number): RGB {
  if (t > 0) return mix(c, WHITE, Math.min(1, t) * 0.8)
  if (t < 0) return mix(c, BLACK, Math.min(1, -t) * 0.72)
  return c
}

/**
 * 把字色从背景亮度上拉开：背景亮就往黑推、背景暗就往白推，
 * 直到差出 `minDelta`（0~1 的亮度差）。
 */
function separate(c: RGB, bgLum: number, minDelta: number): RGB {
  let out = c
  const away = bgLum > 0.5 ? BLACK : WHITE
  for (let i = 0; i < 24 && Math.abs(luminance(out) - bgLum) < minDelta; i++) {
    out = mix(out, away, 0.16)
  }
  return out
}

/**
 * 高亮色：保持同一色相，但往字色的反方向拉一大步。
 * 逐字高亮要的是"一眼看出点到了第几个字"，同色系微调根本看不出来。
 */
function accent(c: RGB, bgLum: number): RGB {
  const out = shift(c, luminance(c) > 0.5 ? -0.62 : 0.62)
  return separate(out, bgLum, 0.5)
}

export const lyricColors = computed<LyricColors>(() => {
  const ap = settings.appearance
  if (ap.colorMode !== 'cover') {
    return {
      current: ap.colorCurrent,
      other: ap.colorOther,
      highlight: ap.colorHighlight,
      stroke: ap.strokeColor,
    }
  }

  // 背景可能也是从封面取的：那种情况下要按"实际会用到的那块底色"来算差
  const bgHex = settings.glass.autoColor ? runtime.coverColor || settings.glass.tint : settings.glass.tint
  const bgLum = lumOf(bgHex)

  let base = parse(runtime.coverColor || FALLBACK)
  base = shift(base, ap.coverTint / 100)
  base = separate(base, bgLum, 0.42)

  const current = hex(base)
  const other = hex(separate(shift(base, bgLum > 0.5 ? -0.3 : 0.26), bgLum, 0.3))
  const highlight = hex(accent(base, bgLum))
  // 浅色字配黑边、深色字配白边
  const stroke = luminance(base) > 0.5 ? '#000000' : '#ffffff'
  return { current, other, highlight, stroke }
})
