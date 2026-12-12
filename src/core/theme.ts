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

function clamp01(v: number): number {
  return v < 0 ? 0 : v > 1 ? 1 : v
}

/** RGB → HSL（h 0~360，s/l 0~1） */
function toHsl(c: RGB): [number, number, number] {
  const r = c[0] / 255
  const g = c[1] / 255
  const b = c[2] / 255
  const max = Math.max(r, g, b)
  const min = Math.min(r, g, b)
  const l = (max + min) / 2
  const d = max - min
  if (d < 1e-6) return [0, 0, l]
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min)
  let h: number
  if (max === r) h = ((g - b) / d + (g < b ? 6 : 0)) * 60
  else if (max === g) h = ((b - r) / d + 2) * 60
  else h = ((r - g) / d + 4) * 60
  return [h, s, l]
}

/** HSL → RGB */
function fromHsl(h: number, s: number, l: number): RGB {
  const hh = ((h % 360) + 360) % 360
  const ss = clamp01(s)
  const ll = clamp01(l)
  const c = (1 - Math.abs(2 * ll - 1)) * ss
  const x = c * (1 - Math.abs(((hh / 60) % 2) - 1))
  const m = ll - c / 2
  let r = 0
  let g = 0
  let b = 0
  if (hh < 60) [r, g, b] = [c, x, 0]
  else if (hh < 120) [r, g, b] = [x, c, 0]
  else if (hh < 180) [r, g, b] = [0, c, x]
  else if (hh < 240) [r, g, b] = [0, x, c]
  else if (hh < 300) [r, g, b] = [x, 0, c]
  else [r, g, b] = [c, 0, x]
  return [(r + m) * 255, (g + m) * 255, (b + m) * 255]
}

/**
 * 把封面主色搬到「玻璃底色上读得清、但仍然是它自己的颜色」的位置。
 *
 * 以前是往黑/白线性混合，一路混到亮度差够为止 —— 深色封面（十有八九是深色）
 * 就被混成了接近纯白，于是用户看到的是"开了封面取色，字还是白的，没变"。
 *
 * 现在改成在 HSL 里只动亮度、保住色相，并给饱和度一个下限：
 * - 深背景：亮度提到 0.62~0.86，观感是"这歌的颜色的浅色版"
 * - 浅背景：亮度压到 0.22~0.40，观感是"深色版"
 * 色相一动没动，所以即使亮度被拉，颜色的身份还在。
 */
function place(c: RGB, bgLum: number): RGB {
  const [h, s0, l0] = toHsl(c)
  const dark = bgLum < 0.5
  // 封面本身很灰时给一点色，否则跟纯白/纯黑没区别
  const s = Math.max(s0, dark ? 0.34 : 0.42)
  const lo = dark ? 0.66 : 0.2
  const hi = dark ? 0.86 : 0.42
  const l = Math.min(hi, Math.max(lo, l0))
  return fromHsl(h, s, l)
}

/** 在 place 的结果上按「加深 / 变浅」再挪一档（-1~1），挪完仍留在可读区间内 */
function tint(c: RGB, t: number, bgLum: number): RGB {
  if (!t) return c
  const [h, s, l] = toHsl(c)
  const dark = bgLum < 0.5
  const span = t > 0 ? (dark ? 0.1 : 0.14) : dark ? 0.22 : 0.16
  const lo = dark ? 0.5 : 0.14
  const hi = dark ? 0.95 : 0.55
  return fromHsl(h, s, Math.min(hi, Math.max(lo, l + t * span)))
}

/**
 * 高亮色：色相往旁边挪一大步 + 亮度反方向。
 * 逐字高亮要的是"一眼看出点到了第几个字"，同色系微调根本看不出来。
 */
function accent(c: RGB, bgLum: number): RGB {
  const [h, s0, l0] = toHsl(c)
  const dark = bgLum < 0.5
  const s = Math.max(s0, 0.7)
  const l = dark ? Math.max(0.82, l0 + 0.18) : Math.min(0.3, l0 - 0.12)
  return fromHsl(h + 150, s, Math.min(0.96, l))
}

/** 其余行：同色相，往背景方向退一档 */
function dim(c: RGB, bgLum: number): RGB {
  const [h, s, l] = toHsl(c)
  const dark = bgLum < 0.5
  const nl = dark ? Math.max(0.52, l - 0.16) : Math.min(0.52, l + 0.12)
  return fromHsl(h, Math.max(0.22, s - 0.12), nl)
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

  const raw = parse(runtime.coverColor || FALLBACK)
  // 先按背景把亮度摆到能读的位置，再叠用户调的深浅
  const base = tint(place(raw, bgLum), ap.coverTint / 100, bgLum)

  const current = hex(base)
  const other = hex(dim(base, bgLum))
  const highlight = hex(accent(base, bgLum))
  // 浅色字配黑边、深色字配白边
  const stroke = luminance(base) > 0.5 ? '#000000' : '#ffffff'
  return { current, other, highlight, stroke }
})
