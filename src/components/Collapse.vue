<script setup lang="ts">
/**
 * 开关打开后才有的设置项。
 *
 * 不用 v-if 直接插进去：那样上下行是"跳"一下。这里把容器 height 从 0
 * 动画到内容高度（height 能触发布局，动画它等于把下面的行顺滑地挤开），
 * 收起时反向挤回去。
 *
 * 为什么不用 `grid-template-rows: 0fr → 1fr`：那条在部分 WebView2 版本上
 * 只过渡了裁切不重排，表现为"内容淡入了、下面的行却直接跳到新位置"
 * （用户反馈的闪烁）。显式量高度再过渡没有这个歧义。
 */
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'

const props = defineProps<{ show: boolean }>()

const root = ref<HTMLElement | null>(null)
const inner = ref<HTMLElement | null>(null)

let ro: ResizeObserver | null = null
let anim: Animation | null = null
let cur = 0
let curW = 0
let first = true

/** 目标高度：收起就是 0，展开是内容实际高度 */
function target(): number {
  if (!props.show) return 0
  return Math.round(inner.value?.offsetHeight ?? 0)
}

function sync(animate: boolean): void {
  const el = root.value
  if (!el) return
  const next = target()
  const prev = cur
  cur = next
  // 宽度变了（窗口被拉窄/拉宽）导致的重排不该做"展开动画"，
  // 那会让拖动窗口的每一帧都追一个 200ms 的补间
  const w = inner.value?.offsetWidth ?? 0
  if (Math.abs(w - curW) > 0.5) {
    curW = w
    animate = false
  }
  el.style.height = `${next}px`
  if (!animate || first || Math.abs(next - prev) < 0.5) {
    first = false
    return
  }
  anim?.cancel()
  anim = el.animate(
    [{ height: `${prev}px` }, { height: `${next}px` }],
    { duration: 200, easing: 'cubic-bezier(0.22, 0.61, 0.36, 1)' },
  )
}

watch(
  () => props.show,
  () => {
    // 等内容真的进/出了 DOM 再量
    void nextTick(() => sync(true))
  },
)

onMounted(() => {
  sync(false)
  if (typeof ResizeObserver !== 'undefined') {
    // 展开状态下内容高度变了（改字号、切语言、提示在不同宽度下折行）也要跟
    ro = new ResizeObserver(() => {
      // 展开中内容自己长高（嵌了别的 Collapse、提示换行）：也走动画，
      // 否则外层会先保持旧高度、再"啪"一下跳到新高度
      if (props.show) sync(true)
    })
    if (inner.value) ro.observe(inner.value)
  }
})

onBeforeUnmount(() => {
  ro?.disconnect()
  ro = null
  anim?.cancel()
  anim = null
})
</script>

<template>
  <div ref="root" class="ex">
    <!-- inert：收起时不可聚焦、不可点，键盘不会 Tab 到看不见的控件上 -->
    <div ref="inner" class="ex-in" :inert="!props.show">
      <slot />
    </div>
  </div>
</template>

<style scoped>
.ex {
  height: 0;
  overflow: hidden;
}

.ex-in {
  display: flow-root;
}

/*
 * 展开区里的提示不要用全局那套 -6px 上边距：
 * 这里上面紧跟的是一行开关（自身没有下边距），负边距会直接压到开关上。
 */
.ex-in :deep(.hint) {
  margin-top: 4px;
}

/* 展开区最后一项不要留出底部间距，否则收起时高度会有个零头 */
.ex-in > :deep(:last-child) {
  margin-bottom: 0;
}
</style>
