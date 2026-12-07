<script setup lang="ts">
/**
 * 音频可视化：把 Rust 推来的 N 段能量画成一条线。
 *
 * 画在 Canvas 上而不是几十个 div：一条折线/曲线一次 stroke 就能画完，
 * 30fps 下开销比每帧改几十个元素的 transform 还低，也不用和布局打架。
 *
 * 位置不在这里算 —— 基线（贴进度条 / 当前行 / 词板上下）由 Board 算好传进来，
 * 因为它才知道进度条和当前句 DOM 的位置。这里只负责"从基线往哪边伸展"。
 */
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { VizFrame } from '../core/bridge'
import { vizData } from '../core/store'
import type { AppSettings } from '../core/store'

const props = defineProps<{
  viz: AppSettings['viz']
  /** Canvas 顶边相对内容区的 y（px） */
  top: number
}>()

const canvas = ref<HTMLCanvasElement | null>(null)
/** 画布高度固定：上下双向伸展也能放下 */
const H = 140
const PAD = 6

let raf = 0
let peaks: number[] = []
let lastDrawn: VizFrame | null = null

function hexToRgb(hex: string): [number, number, number] {
  const m = /^#?([0-9a-fA-F]{6})$/.exec(hex.trim())
  if (!m) return [127, 212, 255]
  const n = parseInt(m[1], 16)
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255]
}

function draw(): void {
  raf = requestAnimationFrame(draw)
  const c = canvas.value
  if (!c || !props.viz.on || !props.viz.wave) return
  // 直接读非响应式数据：30fps 的推送不该惊动 Vue 的依赖系统
  const f = vizData.frame
  if (!f || !f.b.length) return
  // 数据没变就不重画（rAF 比推送快，避免白跑一半帧）
  if (f === lastDrawn) return
  lastDrawn = f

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
  const baseY = dir === 'down' ? PAD : dir === 'up' ? H - PAD : H / 2
  const room = dir === 'both' ? H / 2 - PAD : H - PAD * 2
  const amp = room * 0.92

  const n = f.b.length
  if (peaks.length !== n) peaks = f.b.map((v) => v / 255)

  const ys = f.b.map((v, i) => {
    let val = v / 255
    // 峰值残留：掉得比涨得慢，尾巴不会一闪就没
    if (props.viz.wavePeak) {
      peaks[i] = Math.max(val, peaks[i] - 0.012)
      val = Math.max(val, peaks[i])
    } else {
      peaks[i] = val
    }
    return baseY - val * amp
  })

  const [r, g, b] = hexToRgb(props.viz.waveColor)
  ctx.globalAlpha = Math.max(0, Math.min(1, props.viz.waveAlpha / 100))
  ctx.strokeStyle = `rgb(${r}, ${g}, ${b})`
  ctx.lineWidth = props.viz.waveThickness
  ctx.lineJoin = 'round'
  ctx.lineCap = 'round'

  const path = (flip: boolean): void => {
    ctx.beginPath()
    const y0 = flip ? 2 * baseY - ys[0] : ys[0]
    ctx.moveTo(0, y0)
    if (props.viz.waveCurve && n > 2) {
      for (let i = 1; i < n; i++) {
        const x0 = ((i - 1) / (n - 1)) * w
        const x1 = (i / (n - 1)) * w
        const y1 = flip ? 2 * baseY - ys[i] : ys[i]
        const yp = flip ? 2 * baseY - ys[i - 1] : ys[i - 1]
        ctx.quadraticCurveTo(x0, yp, (x0 + x1) / 2, (yp + y1) / 2)
      }
      const yl = flip ? 2 * baseY - ys[n - 1] : ys[n - 1]
      ctx.lineTo(w, yl)
    } else {
      for (let i = 1; i < n; i++) {
        ctx.lineTo((i / (n - 1)) * w, flip ? 2 * baseY - ys[i] : ys[i])
      }
    }
    ctx.stroke()
  }

  path(false)
  // 上下双向：再画一条镜像线，视觉上是"以基线为中心张开"
  if (dir === 'both') path(true)
  ctx.globalAlpha = 1
}

onMounted(() => {
  raf = requestAnimationFrame(draw)
})
onBeforeUnmount(() => cancelAnimationFrame(raf))
watch(
  () => props.viz.waveDir,
  () => {
    lastDrawn = null
  },
)
</script>

<template>
  <canvas
    v-show="viz.on && viz.wave"
    ref="canvas"
    class="viz"
    :style="{
      top: `${top}px`,
      height: `${H}px`,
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
  z-index: 3;
}
</style>
