<script setup lang="ts">
/**
 * 进度条。未播放部分是一根细线，已播放部分更粗、带发光。
 *
 * 拖拽时用本地比例显示，松手才真正 seek —— 等播放器回报位置会有明显延迟，
 * 拖的时候跟手一点心里才踏实。
 */
import { computed, ref, watch } from 'vue'
import { runtime } from '../core/store'
import { mediaSeek } from '../core/bridge'
import { markUserSeek, clearSeekHold } from '../core/player'

/** 已播放部分的颜色。由 Board.vue 算：默认白色，开启取色时用封面主色 */
const props = defineProps<{ color: string }>()

const dragging = ref(false)
/** 真的拖动过（位移超过 3px）。只为"点击"和"拖拽"区分动画：点击要有过渡，拖拽不能有 */
const moved = ref(false)
const dragRatio = ref(0)
/**
 * 松手后等待"真实位置追上来"的目标比例。
 *
 * 松手瞬间 `runtime.position` 还是 250ms 前那次采样（拖动时线是本地画的），
 * 不等它就直接按读数画，线会先弹回旧位置再跳过来。这里先钉住目标比例，
 * 等读数接近它、或者超时，再交还给真实进度。
 */
const pending = ref<number | null>(null)
let pendingTimer: number | null = null

function clearPending(): void {
  pending.value = null
  if (pendingTimer !== null) {
    clearTimeout(pendingTimer)
    pendingTimer = null
  }
}

/** 发光用同一颜色的低透明度版本，所以得把 #rrggbb 拆成 r,g,b */
const fillStyle = computed(() => {
  const hex = props.color.replace('#', '')
  const full =
    hex.length === 3
      ? hex
          .split('')
          .map((c) => c + c)
          .join('')
      : hex
  const n = parseInt(full, 16)
  const rgb = Number.isNaN(n)
    ? '255, 255, 255'
    : `${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}`
  return {
    background: props.color,
    boxShadow: `0 0 7px rgba(${rgb}, 0.6), 0 0 14px rgba(${rgb}, 0.24)`,
  }
})

const ratio = computed(() => {
  if (dragging.value) return dragRatio.value
  if (pending.value !== null) return pending.value
  if (!runtime.duration) return 0
  return Math.min(1, Math.max(0, runtime.position / runtime.duration))
})

/** 真实进度追上目标（或已经对不上）就把控制权交还 */
watch(
  () => runtime.position,
  (p) => {
    if (pending.value === null || !runtime.duration) return
    if (Math.abs(p / runtime.duration - pending.value) < 0.01) clearPending()
  },
)

function ratioAt(e: PointerEvent): number {
  const el = e.currentTarget as HTMLElement
  const r = el.getBoundingClientRect()
  if (r.width <= 0) return 0
  return Math.min(1, Math.max(0, (e.clientX - r.left) / r.width))
}

function onDown(e: PointerEvent): void {
  if (!runtime.duration) return
  dragging.value = true
  moved.value = false
  dragRatio.value = ratioAt(e)
  try {
    ;(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId)
  } catch {
    /* 个别环境不支持指针捕获，拖拽会差一点但还能用 */
  }
}

function onMove(e: PointerEvent): void {
  if (!dragging.value) return
  const r = ratioAt(e)
  // 3px 以内的抖动不算拖动：单击时保持过渡动画，别一按就把动画关掉
  if (Math.abs(r - dragRatio.value) * (e.currentTarget as HTMLElement).clientWidth > 3) {
    moved.value = true
  }
  dragRatio.value = r
}

function onUp(e: PointerEvent): void {
  if (!dragging.value) return
  dragging.value = false
  try {
    ;(e.currentTarget as HTMLElement).releasePointerCapture(e.pointerId)
  } catch {
    /* ignore */
  }
  if (!runtime.duration) return
  const pos = dragRatio.value * runtime.duration
  pending.value = dragRatio.value
  if (pendingTimer !== null) clearTimeout(pendingTimer)
  pendingTimer = window.setTimeout(clearPending, 3000)

  // 歌词/时钟先对齐到目标位置，并开一个保护窗口 —— 等播放器把 timeline 刷过来
  // 之前，别让旧采样把刚拖到的地方拽回去。
  markUserSeek(pos * 1000)
  void mediaSeek(pos).then((ok) => {
    // 播放器不接受这次 seek（不支持 / 没会话）：立刻放开窗口，让真实进度把线拉回原位
    if (!ok) {
      clearSeekHold()
      clearPending()
    }
  })
}
</script>

<template>
  <div
    class="track"
    :class="{ dragging, 'no-anim': moved }"
    @pointerdown.stop="onDown"
    @pointermove.stop="onMove"
    @pointerup.stop="onUp"
    @pointercancel.stop="onUp"
    @click.stop
  >
    <div class="fill" :style="{ width: `${ratio * 100}%`, ...fillStyle }"></div>
  </div>
</template>

<style scoped>
/* 线只有 2px，命中区给到 10px，不然根本拖不住 */
.track {
  position: relative;
  height: 10px;
  display: flex;
  align-items: center;
  cursor: pointer;
  flex: none;
}

.track::before {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  height: 2px;
  border-radius: 1px;
  background: rgba(255, 255, 255, 0.16);
}

.fill {
  position: absolute;
  left: 0;
  height: 3px;
  border-radius: 2px;
  pointer-events: none;
  transition: width 140ms linear;
}

/* 拖动时别插值，否则手指和线会打架；单击跳转保留 140ms 过渡 */
.track.no-anim .fill {
  transition: none;
}
</style>
