<script setup lang="ts">
/**
 * 音乐响应：把 Rust 推来的 N 段能量画成一排柱子。
 *
 * 画在 Canvas 上而不是几十个 div：一次 fillRect 组就能画完，30fps 下开销比每帧改
 * 几十个元素的 transform 还低，也不用和布局打架。
 *
 * 位置不在这里算 —— 基线（贴进度条 / 当前行 / 词板上下）由 Board 算好传进来，
 * 因为它才知道进度条和当前句 DOM 的位置。这里只负责"从基线往哪边跳、跳多高"。
 *
 * 柱高 = 最低高度 + 能量 × (最高高度 − 最低高度)，所以没声音时也留一排矮柱，
 * 不会整块消失。
 */
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { VizFrame } from '../core/bridge'
import { VIZ_PAD, runtime, vizCanvasHeight, vizData } from '../core/store'
import type { AppSettings } from '../core/store'

const props = defineProps<{
  viz: AppSettings['viz']
  /** Canvas 顶边相对内容区的 y（px） */
  top: number
}>()

const canvas = ref<HTMLCanvasElement | null>(null)

let raf = 0
let peaks: number[] = []
let lastDrawn: VizFrame | null = null

function hexToRgb(hex: string): [number, number, number] {
  const m = /^#?([0-9a-fA-F]{6})$/.exec(hex.trim())
  if (!m) return [127, 212, 255]
  const n = parseInt(m[1], 16)
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255]
}

/**
 * 从封面取色时的加深 / 变浅。
 *
 * `tint` 是 -100~100：负数往黑里压（深色玻璃上更耐看），正数往白里提
 * （浅色背景下才看得清）。0 就用封面原色。
 */
function adjust([r, g, b]: [number, number, number], tint: number): [number, number, number] {
  const t = Math.max(-100, Math.min(100, tint)) / 100
  const mix = (v: number): number => {
    if (t < 0) return v * (1 + t * 0.78)
    return v + (255 - v) * (t * 0.7)
  }
  const k = (v: number) => Math.round(Math.max(0, Math.min(255, mix(v))))
  return [k(r), k(g), k(b)]
}

function draw(): void {
  raf = requestAnimationFrame(draw)
  const c = canvas.value
  if (!c) return
  if (!props.viz.on) return
  // 直接读非响应式数据：30fps 的推送不该惊动 Vue 的依赖系统
  const f = vizData.frame
  if (!f || !f.b.length) return
  // 彩色渐变在滚动时每帧都要重画；其余情况数据没变就不重画（rAF 比推送快）
  const scrolling = props.viz.waveColorMode === 'rainbow' && props.viz.waveScroll > 0
  if (f === lastDrawn && !scrolling) return
  lastDrawn = f

  const H = vizCanvasHeight(props.viz)
  const dpr = window.devicePixelRatio || 1
  const w = c.clientWidth
  if (w < 4) return
  if (c.width !== Math.round(w * dpr) || c.height !== Math.round(H * dpr)) {
    c.width = Math.round(w * dpr)
    c.height = Math.round(H * dpr)
  }
  const ctx = c.getContext('2d')
  if (!ctx) return
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
  ctx.clearRect(0, 0, w, H)

  const dir = props.viz.waveDir
  const maxH = Math.max(12, props.viz.barMaxH)
  const minH = Math.max(0, Math.min(props.viz.barMinH, maxH))
  const span = maxH - minH

  /**
   * 基线：柱子从这里往外长。
   * up = 底边往上长；down = 顶边往下长；both = 中线往两边同时长。
   */
  const baseY = dir === 'down' ? VIZ_PAD : dir === 'up' ? H - VIZ_PAD : H / 2

  const n = f.b.length
  if (peaks.length !== n) peaks = f.b.map((v) => v / 255)

  const vals = f.b.map((v, i) => {
    let val = v / 255
    // 峰值残留：掉得比涨得慢，尾巴不会一闪就没
    if (props.viz.wavePeak) {
      peaks[i] = Math.max(val, peaks[i] - 0.012)
      val = Math.max(val, peaks[i])
    } else {
      peaks[i] = val
    }
    return val
  })

  const slot = w / n
  const barW = Math.max(1, slot * (props.viz.barWidth / 100))
  const radius = Math.min(barW / 2, 3)

  // 取色：单色 / 彩色（从左到右的彩虹，会滚动）/ 从封面取色（加深变浅可调）
  ctx.globalAlpha = Math.max(0, Math.min(1, props.viz.waveAlpha / 100))
  const mode = props.viz.waveColorMode
  if (mode === 'rainbow') {
    // 渐变带宽取 1.5 个画布宽，按时间平移起点 → 颜色整体往左滚。
    // 速度映射 ×6：以前 ×1.2 时最快也才 120px/s，看着像"一格一格跳"，
    // 实际是画面几乎不动、只有柱高在跳。
    const phase = (performance.now() / 1000) * (props.viz.waveScroll * 6) // px
    const span = w * 1.5
    const x0 = -((phase % span) + span) % span
    const grad = ctx.createLinearGradient(x0, 0, x0 + span, 0)
    for (let k = 0; k <= 12; k++) grad.addColorStop(k / 12, `hsl(${k * 30}, 88%, 62%)`)
    ctx.fillStyle = grad
  } else if (mode === 'cover') {
    const [r, g, b] = adjust(hexToRgb(runtime.coverColor || props.viz.waveColor), props.viz.coverTint)
    ctx.fillStyle = `rgb(${r}, ${g}, ${b})`
  } else {
    const [r, g, b] = hexToRgb(props.viz.waveColor)
    ctx.fillStyle = `rgb(${r}, ${g}, ${b})`
  }

  // 圆角矩形：柱子短的时候半径要跟着收，否则会画成一个胶囊
  const bar = (x: number, y: number, bw: number, bh: number): void => {
    const rr = Math.min(radius, bh / 2, bw / 2)
    if (rr <= 0.5) {
      ctx.fillRect(x, y, bw, bh)
      return
    }
    ctx.beginPath()
    ctx.moveTo(x + rr, y)
    ctx.lineTo(x + bw - rr, y)
    ctx.quadraticCurveTo(x + bw, y, x + bw, y + rr)
    ctx.lineTo(x + bw, y + bh - rr)
    ctx.quadraticCurveTo(x + bw, y + bh, x + bw - rr, y + bh)
    ctx.lineTo(x + rr, y + bh)
    ctx.quadraticCurveTo(x, y + bh, x, y + bh - rr)
    ctx.lineTo(x, y + rr)
    ctx.quadraticCurveTo(x, y, x + rr, y)
    ctx.closePath()
    ctx.fill()
  }

  for (let i = 0; i < n; i++) {
    const h = minH + vals[i] * span
    const x = i * slot + (slot - barW) / 2
    if (dir === 'both') {
      // 上下各伸一半，但**一根柱子整体画**：分成两段画会在中线留下一道缝，看着是断开的
      bar(x, baseY - h, barW, h * 2)
    } else if (dir === 'down') {
      bar(x, baseY, barW, h)
    } else {
      bar(x, baseY - h, barW, h)
    }
  }
  ctx.globalAlpha = 1
}

onMounted(() => {
  raf = requestAnimationFrame(draw)
})
onBeforeUnmount(() => cancelAnimationFrame(raf))
// 形状类参数变了要立刻重画一帧，别等下一份数据
watch(
  () => [
    props.viz.waveDir,
    props.viz.barMaxH,
    props.viz.barMinH,
    props.viz.barWidth,
    props.viz.waveColorMode,
    props.viz.waveScroll,
    props.viz.coverTint,
    props.viz.waveColor,
  ],
  () => {
    lastDrawn = null
  },
)
</script>

<template>
  <canvas
    v-show="viz.on"
    ref="canvas"
    class="viz"
    :style="{
      top: `${top}px`,
      height: `${vizCanvasHeight(viz)}px`,
      width: `${viz.waveWidth}%`,
      left: '50%',
      transform: 'translateX(-50%)',
    }"
  ></canvas>
</template>

<style scoped>
.viz {
  position: absolute;
  pointer-events: none;
  /* 压在歌词下面：柱状图是背景层的装饰，不能盖住字。
     歌词舞台在 Board.vue 里给了更高的层级（.stage-wrap z-index: 2）。 */
  z-index: 1;
}
</style>
