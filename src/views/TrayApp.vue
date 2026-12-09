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
import { initPlayer, pumpIfStale } from '../core/player'
import { isTauri, logLine, trayReposition } from '../core/bridge'

const inner = ref<HTMLElement | null>(null)
/** 文字的可用盒子（.line 的父级）：量宽度要对它，不是对文字本身 */
const trackEl = ref<HTMLElement | null>(null)
const needScroll = ref(false)
const now = ref(clock.read())
let tickTimer: ReturnType<typeof setInterval> | null = null
let syncTimer: ReturnType<typeof setInterval> | null = null
let stopPlayer: (() => void) | null = null
let ro: ResizeObserver | null = null
/** 上一次真正显示的是哪一句（换句才触发重排与滚动重置） */
const shownIdx = ref(-2)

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

/**
 * 文字颜色：单色，或者从当前封面取色。
 *
 * 取封面色直接拿来当字色常常太暗（任务栏本身就是深色），所以按亮度提一档：
 * 亮度低于 0.62 就往白色方向混，保持色相不变、只保证读得清。
 */
function hexToRgb(hex: string): [number, number, number] {
  const m = /^#?([0-9a-fA-F]{6})$/.exec(hex.trim())
  if (!m) return [255, 255, 255]
  const n = parseInt(m[1], 16)
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255]
}

function liftForReadability(hex: string): string {
  let [r, g, b] = hexToRgb(hex)
  for (let i = 0; i < 3 && (0.299 * r + 0.587 * g + 0.114 * b) / 255 < 0.62; i++) {
    r = Math.round(r + (255 - r) * 0.28)
    g = Math.round(g + (255 - g) * 0.28)
    b = Math.round(b + (255 - b) * 0.28)
  }
  return `rgb(${r}, ${g}, ${b})`
}

const textColor = computed(() => {
  if (settings.tray.colorMode === 'cover' && runtime.coverColor) {
    return liftForReadability(runtime.coverColor)
  }
  return settings.tray.color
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

/**
 * 实际画出来的那一行。
 *
 * 「显示范围预览」打开时即使没歌也要画一条底色出来 —— 用户就是要看这条多宽、
 * 摆在哪儿，空着就看不见了。
 */
const shown = computed(() => {
  if (text.value) return text.value
  if (!settings.tray.debug) return ''
  const where = settings.tray.autoAvoid ? '自动避让' : `固定${settings.tray.position === 'left' ? '左' : settings.tray.position === 'right' ? '右' : '中'}`
  return `最宽 ${settings.tray.maxWidth}px · ${where}`
})

/** 当前这一句是不是已经"挂"太久了（间奏 / 曲末没有新句子）—— 淡一点，别让人以为卡死 */
const idle = computed(() => {
  const l = curLine.value
  if (!l) return false
  return now.value - l.start > 12000
})

/** 缩到极限还放不下时改用省略号兜底（缩成 0.5 倍以下就看不清了） */
const shrinkClip = ref(false)

function measure(): void {
  const el = inner.value
  const box = trackEl.value
  if (!el || !box) return
  const mode = settings.tray.scroll
  // 先回到基准字号量一次：不这么做的话，上一句缩过的字号会留到这一句，
  // 越缩越小（累乘）。
  el.style.fontSize = ''
  const avail = box.clientWidth
  const content = el.scrollWidth
  const over = content - avail
  if (mode === 'shrink') {
    // 用**字号**缩，不用 transform。
    //
    // transform 的缩放只影响绘制、不影响布局：文字仍然按原宽度排版、
    // 超出容器的部分已经被 overflow:hidden 裁掉了，再整块缩小只会把
    // "裁剩的那一截"缩小 —— 看起来就是"超出最大宽度后显示不全"。
    // 改字号是从布局层面重排，缩多少就真的放得下多少。
    const ratio = avail / Math.max(1, content)
    const fit = Math.max(0.55, Math.min(1, ratio))
    if (fit < 1) el.style.fontSize = `${(settings.tray.fontSize * fit).toFixed(1)}px`
    // 缩到下限还放不下就走省略号，别让字糊成一团
    shrinkClip.value = ratio < 0.55
    needScroll.value = false
    return
  }
  shrinkClip.value = false
  if (mode !== 'scroll') {
    needScroll.value = false
    return
  }
  needScroll.value = over > 4
  if (needScroll.value) el.style.setProperty('--dist', `${over}px`)
}

/**
 * 行元素一出现就量一次。
 *
 * 换句是 `transition mode="out-in"`：旧行先淡出、新行后进来，中间有一小段
 * `inner` 是 null。只在 idx 变化的 nextTick 里量，很可能正好落在这段空窗里，
 * measure() 直接 return —— 于是"超出最大宽度也不会缩小"（用户实测）。
 * 盯 ref 本身最稳：元素真的挂上了才量。
 */
watch(inner, (el) => {
  if (el) void nextTick(measure)
})

/** 换句时重新量一次宽度、让 Rust 重算一次位置（用户要求"每句识别一次"） */
watch(
  () => idx.value,
  (v) => {
    if (v === shownIdx.value) return
    shownIdx.value = v
    void nextTick(measure)
    if (isTauri) {
      // 一句一行：既方便复盘"歌词有没有在走"，也能看出是不是整个窗口冻住了
      // （后面一句都没有 = 前端的定时器没跑，不是歌词没拿到）
      void logLine(
        'INFO',
        `任务栏歌词：第 ${v + 1} 句「${(text.value || '（空）').slice(0, 24)}」`,
      )
      void trayReposition()
    }
  },
)

watch(
  () => [settings.tray.fontSize, settings.tray.scroll, settings.tray.showTitle],
  () => void nextTick(measure),
)

onMounted(async () => {
  // 每窗口独立跑一遍播放循环：tick 是广播的，歌词命中缓存不会重新联网
  try {
    stopPlayer = await initPlayer()
    void logLine('INFO', '任务栏歌词窗口：播放循环已启动')
  } catch (e) {
    // 播放循环挂了这个窗口就永远不会换词，得留痕（否则日志里一条都没有）
    void logLine('ERROR', `任务栏歌词窗口：播放循环启动失败（${String(e)}）`)
  }
  tickTimer = setInterval(() => {
    // 换歌、等新歌词下来这段时间：冻住时间，别让旧歌词按新歌的 0 秒跳回第一句
    if (!runtime.loading) now.value = clock.read()
    checkFrozen()
    heartbeat()
    // 事件断了就自己拉快照：否则这个窗口的时钟只会一路外推，卡在上一句
    void pumpIfStale()
  }, 120)
  syncTimer = setInterval(pullSettings, 900)
  // 窗口宽度会变（最大宽度、避让空档变化），字号却没变 —— 只靠换句时的
  // measure() 会漏掉"宽度变了"这种情况，字就一直是按旧宽度缩的。
  // 直接盯容器尺寸，变了就重量一次。
  if (typeof ResizeObserver !== 'undefined') {
    ro = new ResizeObserver(() => void nextTick(measure))
    const root = document.querySelector('.tray')
    if (root) ro.observe(root)
  }
  await nextTick(measure)
  void logLine(
    'INFO',
    `任务栏歌词窗口：挂载 doc=${doc.value ? doc.value.lines.length : 0}行 ` +
      `曲目=${runtime.trackTitle || '无'} 显形=${runtime.revealed ? 1 : 0}`,
  )
})

/**
 * 心跳：每 20 秒一行，记下"这个窗口自己看到的"歌词状态。
 *
 * 出问题时能一眼分清三种情况：
 * - 有心跳、idx 一直是 -1 → 时钟没被推起来（播放器没在播，或 tick 没到）
 * - 有心跳、idx 在变、任务栏没变 → 文本渲染/窗口位置的问题
 * - 没有心跳 → 这个窗口的定时器被挂起了（被遮挡）
 */
let lastBeat = 0
function heartbeat(): void {
  if (!isTauri) return
  const t = Date.now()
  if (t - lastBeat < 20000) return
  lastBeat = t
  void logLine(
    'INFO',
    `任务栏歌词窗口：心跳 idx=${idx.value} now=${(now.value / 1000).toFixed(1)}s ` +
      `行数=${doc.value ? doc.value.lines.length : 0} 播放=${runtime.playing ? 1 : 0}`,
  )
}

/**
 * 自检：在播、有歌词，曲子时间却 5 秒没动 —— 说明这个窗口被冻住了。
 *
 * 定时器真被挂起时这条日志本身也写不出来，但只要能写出来，就说明是
 * 「时钟没被 tick 推起来」而不是「窗口被挂起」，两种原因的排查方向完全不同。
 */
let lastNow = -1
let lastMoveAt = 0
let frozenReported = false
function checkFrozen(): void {
  if (!isTauri) return
  if (!runtime.playing || !runtime.doc) {
    lastNow = -1
    frozenReported = false
    return
  }
  const v = now.value
  if (v !== lastNow) {
    if (lastNow < 0) lastMoveAt = Date.now()
    lastNow = v
    frozenReported = false
    return
  }
  if (lastMoveAt === 0) {
    lastMoveAt = Date.now()
    return
  }
  if (!frozenReported && Date.now() - lastMoveAt > 5000) {
    frozenReported = true
    void logLine('WARN', '任务栏歌词：时间 5 秒没前进（时钟没被 tick 推起来）')
  }
}

onBeforeUnmount(() => {
  ro?.disconnect()
  ro = null
  if (tickTimer) clearInterval(tickTimer)
  if (syncTimer) clearInterval(syncTimer)
  stopPlayer?.()
})
</script>

<template>
  <div
    class="tray"
    :class="{ dbg: settings.tray.debug }"
    :style="{
      fontSize: `${settings.tray.fontSize}px`,
      fontWeight: String(settings.tray.fontWeight),
      fontFamily: settings.tray.fontFamily,
      color: textColor,
      paddingLeft: '10px',
      paddingRight: '10px',
    }"
  >
    <div ref="trackEl" class="track">
      <!--
        不加 mode="out-in"：那是"旧的先完全消失、新的再出现"，
        滑动切换就变成了"消失 → 出现"。两条线绝对定位叠在同一个格子里，
        旧的上滑出去、新的从下面顶上来，同一时刻都在动，才是真的滑动。
      -->
      <transition :name="settings.tray.anim === 'none' ? '' : `t-${settings.tray.anim}`">
        <div
          v-if="shown"
          :key="idx"
          class="line"
          :style="{
            justifyContent:
              settings.tray.align === 'left'
                ? 'flex-start'
                : settings.tray.align === 'right'
                  ? 'flex-end'
                  : 'center',
          }"
        >
          <span
            ref="inner"
            class="fit"
            :class="{
              scroll: needScroll,
              ellipsis: settings.tray.scroll === 'ellipsis' || shrinkClip,
              idle,
            }"
          >
            {{ shown }}
          </span>
        </div>
      </transition>
    </div>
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

/* 显示范围预览：把窗口实际占的那块画出来，调最大宽度 / 微调时一眼能看到边界。
   用真边框而不是 inset 阴影：阴影在 150% 缩放下会被合成器抹成一边粗一边细。 */
.tray.dbg {
  background: rgba(0, 0, 0, 0.55);
  border: 1px solid rgba(127, 212, 255, 0.92);
}

/* 文字的可用盒子：换句时新旧两行都在这块里叠着走 */
.track {
  position: relative;
  flex: 1;
  min-width: 0;
  height: 100%;
  overflow: hidden;
}

.line {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  overflow: hidden;
  transition: opacity 400ms ease;
}

.fit {
  white-space: nowrap;
  transition: opacity 400ms ease;
}

/* 间奏 / 曲末：这一句已经挂了 12 秒以上还没有下一句。
   一律保持原样的话，用户会以为"卡在一句"不动了 —— 淡一半表示"现在没有新词"。 */
.fit.idle {
  opacity: 0.42;
}

.fit.ellipsis {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
}

.fit.scroll {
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

/* 滑动：旧句上移出、新句自下推上来，同时进行 */
.t-slide-enter-active,
.t-slide-leave-active {
  transition:
    transform 220ms cubic-bezier(0.22, 0.61, 0.36, 1),
    opacity 220ms ease;
}
.t-slide-enter-from {
  transform: translateY(100%);
  opacity: 0;
}
.t-slide-leave-to {
  transform: translateY(-100%);
  opacity: 0;
}
</style>
