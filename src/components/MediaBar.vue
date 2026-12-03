<script setup lang="ts">
/**
 * 媒体操控：上一曲 / 播放暂停 / 下一曲。
 *
 * 只负责发命令 —— 位置由 Board.vue 按「歌词信息文本在哪一侧」摆，
 * 这里不做任何布局判断。
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { runtime } from '../core/store'
import { mediaNext, mediaPrev, mediaToggle } from '../core/bridge'
import { assumePlaying } from '../core/player'

/** 按钮底色。由 Board.vue 算好传进来（默认暗色，或跟随封面取色） */
const props = defineProps<{
  bg: string
  /** 三个按钮各自开不开。至少保证有一个（设置页里约束） */
  parts: { prev: boolean; toggle: boolean; next: boolean; bar: boolean }
}>()

function prev(): void {
  void mediaPrev()
}

function next(): void {
  void mediaNext()
}

/**
 * 乐观状态：点下去先按"已经切了"画图标。
 *
 * SMTC 的 TryTogglePlayPauseAsync 要等播放器回话才算完（网易云这类常在 0.5~1 秒），
 * 而且等待期间我们那条 250ms 的采样也会被同一个会话对象挡住 —— 干等真实状态
 * 的话，按钮要过一秒才变，看着就像"没点上"。这里先翻转，真实状态回来后对齐。
 */
const optimistic = ref<boolean | null>(null)
const shownPlaying = computed(() => optimistic.value ?? runtime.playing)
let holdTimer: number | null = null

function clearHold(): void {
  if (holdTimer) {
    clearTimeout(holdTimer)
    holdTimer = null
  }
}

watch(
  () => runtime.playing,
  (v) => {
    // 真实状态追上了（播放器已经切过去），或者和预期相反，都交给真实值
    if (optimistic.value !== null) {
      optimistic.value = null
      clearHold()
    }
    void v
  },
)

async function toggle(): Promise<void> {
  // 上一次还没落地就忽略连点，否则会连发两次把播放器切回原样
  if (optimistic.value !== null) return
  const want = !runtime.playing
  optimistic.value = want
  const ok = await mediaToggle()
  if (!ok) {
    optimistic.value = null
    clearHold()
    return
  }
  // 命令成功 = 播放器已收下，但它的 SMTC 状态可能十几秒后才更新。
  // 交给播放器那层先按"切过去了"走（图标、时钟、词板显隐都跟着），
  // 真值追上或 4 秒到期自动交还 —— 只靠这里 2 秒的兜底会让整块界面干等。
  assumePlaying(want)
  clearHold()
  // 兜底：万一真实状态一直没变（播放器不回报），2 秒后回到真实值
  holdTimer = window.setTimeout(() => {
    optimistic.value = null
    holdTimer = null
  }, 2000)
}

onBeforeUnmount(clearHold)
</script>

<template>
  <div class="media-bar" :style="{ '--mbtn-bg': bg }">
    <button v-if="props.parts.prev" class="mbtn" title="上一曲" @click.stop="prev">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
        <path d="M7 6v12" />
        <path d="M18 6.5 10 12l8 5.5z" fill="currentColor" stroke="none" />
      </svg>
    </button>
    <button
      v-if="props.parts.toggle"
      class="mbtn play"
      :title="shownPlaying ? '暂停' : '播放'"
      @click.stop="toggle"
    >
      <svg
        v-if="shownPlaying"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="2.2"
        stroke-linecap="round"
      >
        <path d="M9.5 6v12" />
        <path d="M14.5 6v12" />
      </svg>
      <svg v-else viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
        <path d="M8.5 5.5 19 12 8.5 18.5z" fill="currentColor" stroke="none" />
      </svg>
    </button>
    <button v-if="props.parts.next" class="mbtn" title="下一曲" @click.stop="next">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
        <path d="M17 6v12" />
        <path d="M6 6.5 14 12l-8 5.5z" fill="currentColor" stroke="none" />
      </svg>
    </button>
  </div>
</template>

<style scoped>
.media-bar {
  display: flex;
  align-items: center;
  gap: 1px;
  flex: none;
}

.mbtn {
  width: 26px;
  height: 26px;
  display: grid;
  place-items: center;
  padding: 0;
  border: none;
  border-radius: 6px;
  background: var(--mbtn-bg, rgba(0, 0, 0, 0.3));
  color: rgba(255, 255, 255, 0.78);
  cursor: pointer;
  transition:
    filter 120ms ease,
    color 120ms ease;
}

/* 底色可能是任意取色出来的深色，hover 只能靠提亮而不是叠白 */
/* 点完不要留一圈系统焦点框：词板是无边框浮层，那圈蓝边特别扎眼 */
.mbtn:focus,
.mbtn:focus-visible {
  outline: none;
}

.mbtn {
  -webkit-tap-highlight-color: transparent;
}

.mbtn:hover {
  filter: brightness(1.45);
  color: #fff;
}

.mbtn:active {
  filter: brightness(1.7);
}

.mbtn svg {
  width: 15px;
  height: 15px;
}

/* 播放/暂停是主操作，常态就比左右两个亮一点 */
.mbtn.play {
  filter: brightness(1.22);
  color: #fff;
}

.mbtn.play:hover {
  filter: brightness(1.6);
}
</style>
