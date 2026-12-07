<script setup lang="ts">
/**
 * 任务栏歌词窗口。
 *
 * 只做一件事：把"当前这一句"画成一行字。位置由 Rust 算（任务栏几何 + 图标避让），
 * 这里只管排版和换句动画。
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { pullSettings, runtime, settings } from '../core/store'
import { clock } from '../core/clock'
import { initPlayer } from '../core/player'
import { isTauri, trayReposition } from '../core/bridge'

const inner = ref<HTMLElement | null>(null)
const needScroll = ref(false)
const now = ref(clock.read())
let tickTimer: ReturnType<typeof setInterval> | null = null
let syncTimer: ReturnType<typeof setInterval> | null = null
let stopPlayer: (() => void) | null = null
/** 上一次真正显示的是哪一句（换句才触发重排与滚动重置） */
const shownIdx = ref(-1)

const doc = computed(() => runtime.doc)

/** 当前该显示哪一句：最后一句 start <= 现在 */
const idx = computed(() => {
  const d = doc.value
  if (!d || !d.lines.length) return -1
  let i = -1
  for (let k = 0; k < d.lines.length; k++) {
    if (d.lines[k].start <= now.value) i = k
    else break
  }
  return i
})

const curLine = computed(() => {
  const d = doc.value
  const i = idx.value
  if (!d || i < 0 || i >= d.lines.length) return null
  return d.lines[i]
})

/** 拼出这一行要显示的内容：按设置决定带不带歌名 / 歌手 */
const text = computed(() => {
  const t = curLine.value?.text?.trim() || ''
  const parts: string[] = []
  if (settings.tray.showTitle && runtime.trackTitle) parts.push(runtime.trackTitle)
  if (settings.tray.showArtist && runtime.trackArtist) parts.push(runtime.trackArtist)
  if (settings.tray.showLyric && t) parts.push(t)
  if (parts.length) return parts.join('  ·  ')
  // 没歌词时的处理
  if (settings.tray.noLyric === 'title') return runtime.trackTitle || ''
  return ''
})

function measure(): void {
  const el = inner.value
  if (!el) return
  const mode = settings.tray.scroll
  const over = el.scrollWidth - el.clientWidth
  // 缩小模式：按"内容宽 / 容器宽"等比缩，字号本身不变（避免换句时字号跳）
  if (mode === 'shrink') {
    const ratio = el.clientWidth / Math.max(1, el.scrollWidth)
    el.style.setProperty('--fit', String(Math.min(1, ratio)))
    needScroll.value = false
    return
  }
  el.style.setProperty('--fit', '1')
  if (mode !== 'scroll') {
    needScroll.value = false
    return
  }
  needScroll.value = over > 4
  if (needScroll.value) el.style.setProperty('--dist', `${over}px`)
}

/** 换句时重新量一次宽度、让 Rust 重算一次位置（用户要求"每句识别一次"） */
watch(
  () => idx.value,
  (v) => {
    if (v === shownIdx.value) return
    shownIdx.value = v
    void nextTick(measure)
    if (isTauri) void trayReposition()
  },
)

watch(
  () => [settings.tray.fontSize, settings.tray.scroll, settings.tray.showTitle],
  () => void nextTick(measure),
)

onMounted(async () => {
  // 每窗口独立跑一遍播放循环：tick 是广播的，歌词命中缓存不会重新联网
  stopPlayer = await initPlayer()
  tickTimer = setInterval(() => {
    now.value = clock.read()
  }, 120)
  syncTimer = setInterval(pullSettings, 900)
  await nextTick(measure)
})

onBeforeUnmount(() => {
  if (tickTimer) clearInterval(tickTimer)
  if (syncTimer) clearInterval(syncTimer)
  stopPlayer?.()
})
</script>

<template>
  <div
    class="tray"
    :style="{
      fontSize: `${settings.tray.fontSize}px`,
      fontWeight: String(settings.tray.fontWeight),
      fontFamily: settings.tray.fontFamily,
      color: settings.tray.color,
      justifyContent:
        settings.tray.align === 'left'
          ? 'flex-start'
          : settings.tray.align === 'right'
            ? 'flex-end'
            : 'center',
      paddingLeft: '10px',
      paddingRight: '10px',
    }"
  >
    <transition :name="settings.tray.anim === 'none' ? '' : `t-${settings.tray.anim}`" mode="out-in">
      <div
        v-if="text"
        :key="idx"
        ref="inner"
        class="line"
        :class="{
          scroll: needScroll,
          ellipsis: settings.tray.scroll === 'ellipsis',
          shrink: settings.tray.scroll === 'shrink',
        }"
      >
        {{ text }}
      </div>
    </transition>
  </div>
</template>

<style>
* {
  box-sizing: border-box;
}
html,
body,
#app {
  height: 100%;
  margin: 0;
  background: transparent;
  overflow: hidden;
}

.tray {
  height: 100%;
  display: flex;
  align-items: center;
  overflow: hidden;
  line-height: 1.2;
  /* 任务栏底色不确定：一层淡阴影保证任何底色上都读得清 */
  text-shadow: 0 1px 2px rgba(0, 0, 0, 0.75);
  user-select: none;
}

.line {
  max-width: 100%;
  white-space: nowrap;
}

.line.ellipsis {
  overflow: hidden;
  text-overflow: ellipsis;
}

.line.shrink {
  /* 缩到放得下：用 transform 等比缩，不改字号避免抖动 */
  max-width: 100%;
  overflow: hidden;
  transform: scale(var(--fit, 1));
}
.tray[data-align='left'] .line.shrink {
  transform-origin: left center;
}
.tray[data-align='center'] .line.shrink {
  transform-origin: center center;
}
.tray[data-align='right'] .line.shrink {
  transform-origin: right center;
}

.line.scroll {
  animation: tray-marquee 12s linear infinite alternate;
}

@keyframes tray-marquee {
  0%,
  8% {
    transform: translateX(0);
  }
  92%,
  100% {
    transform: translateX(calc(-1 * var(--dist, 0px)));
  }
}

.t-fade-enter-active,
.t-fade-leave-active {
  transition: opacity 180ms ease;
}
.t-fade-enter-from,
.t-fade-leave-to {
  opacity: 0;
}

.t-slide-enter-active,
.t-slide-leave-active {
  transition:
    opacity 160ms ease,
    transform 160ms ease;
}
.t-slide-enter-from {
  opacity: 0;
  transform: translateY(6px);
}
.t-slide-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}
</style>
