<script setup lang="ts">
/**
 * 高度过渡容器。
 *
 * 设置页里很多"内容整块换成另一块"的地方（自动/手动匹配、当前播放/手动搜索、
 * 开关带出来的那几行）：直接换，下面所有内容会瞬间跳到新位置，看着像闪一下。
 * 这里把容器的 height 从旧值动画到新值（高度是能触发重排的属性，动画它
 * 等于把下面的行"顺滑地推过去"）。
 *
 * 配合 `<transition>` 使用时记得让离场元素脱离流
 * （`.lk-leave-active { position: absolute }`），否则两个块会同时占高度。
 */
import { onBeforeUnmount, onMounted, ref } from 'vue'

const root = ref<HTMLElement | null>(null)
const inner = ref<HTMLElement | null>(null)

let ro: ResizeObserver | null = null
let anim: Animation | null = null
let last = 0
let lastW = 0

function sync(animate: boolean): void {
  const el = root.value
  const box = inner.value
  if (!el || !box) return
  // offsetHeight 才算得上真实占位（scrollHeight 不含子元素外边距，
  // 但这里 inner 是 flow-root，子元素 margin 不会溢出，两个值是一致的）
  const next = Math.round(box.offsetHeight)
  const prev = last
  const w = box.offsetWidth
  if (Math.abs(w - lastW) > 0.5) {
    lastW = w
    animate = false
  }
  last = next
  el.style.height = `${next}px`
  if (!animate || Math.abs(next - prev) < 0.5) return
  anim?.cancel()
  anim = el.animate(
    [{ height: `${prev}px` }, { height: `${next}px` }],
    { duration: 200, easing: 'cubic-bezier(0.22, 0.61, 0.36, 1)' },
  )
}

onMounted(() => {
  sync(false)
  if (typeof ResizeObserver !== 'undefined') {
    // 内容自己变了（切页、开关带出更多行、换文案）也跟着过渡
    ro = new ResizeObserver(() => sync(true))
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
  <div ref="root" class="autoh">
    <div ref="inner" class="autoh-in"><slot /></div>
  </div>
</template>

<style scoped>
/* position: relative 是必须的：配合 `.sw-leave-active { position: absolute }`
   时，离场块要贴着这个容器定位。anchors 一旦缺失，绝对定位会退回初始包含块，
   表现是切换时那一块"跳到页面顶部再归位"。 */
.autoh {
  position: relative;
  overflow: hidden;
}

/* flow-root：子元素的上外边距不会"穿透"到容器外面，
   量出来的高度才和肉眼看到的一致 */
.autoh-in {
  display: flow-root;
}
</style>
