<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, watch } from 'vue'

/**
 * 滑块 + 数值框。
 *
 * 数字框只在「回车 / 失焦」时提交，不在每次按键时回写 —— 否则想输 200 时，
 * 敲下 `2` 就会被当成 2 立刻生效，滑块的当前值被冲掉。
 * 超出范围不静默吞掉：夹到边界的同时在框下面弹一句"范围 1 – 100"，
 * 样式跟游戏模式里那些置灰开关的气泡一致。
 */
const props = withDefaults(
  defineProps<{
    modelValue: number
    min: number
    max: number
    step?: number
    unit?: string
    /** 显示几位小数，默认按 step 推 */
    decimals?: number
  }>(),
  { step: 1, unit: '', decimals: -1 },
)

const emit = defineEmits<{ 'update:modelValue': [number] }>()

function digits(step: number): number {
  const s = String(step)
  const i = s.indexOf('.')
  return i < 0 ? 0 : s.length - i - 1
}

const dec = () => (props.decimals >= 0 ? props.decimals : digits(props.step))

function fmt(n: number): string {
  const d = dec()
  return d > 0 ? n.toFixed(d) : String(Math.round(n))
}

const draft = ref(fmt(props.modelValue))
/** 正在输入时不要让外部更新把半截内容冲掉 */
let typing = false

watch(
  () => props.modelValue,
  (v) => {
    if (!typing) draft.value = fmt(v)
  },
)

const bound = () => `范围 ${fmt(props.min)} – ${fmt(props.max)}${props.unit}`

const tip = ref<{ text: string; x: number; y: number } | null>(null)
let timer: number | null = null

function showTip(text: string, el: HTMLElement): void {
  const r = el.getBoundingClientRect()
  tip.value = { text, x: r.left + r.width / 2, y: r.bottom + 8 }
  if (timer) clearTimeout(timer)
  timer = window.setTimeout(() => {
    tip.value = null
    timer = null
  }, 2000)
}

onBeforeUnmount(() => {
  if (timer) clearTimeout(timer)
})

function onSlide(e: Event): void {
  const v = Number((e.target as HTMLInputElement).value)
  draft.value = fmt(v)
  emit('update:modelValue', v)
}

function commit(el: HTMLInputElement): void {
  typing = false
  const raw = el.value.trim()
  const n = Number(raw)
  if (raw === '' || Number.isNaN(n)) {
    draft.value = fmt(props.modelValue)
    return
  }
  if (n < props.min || n > props.max) {
    void nextTick(() => showTip(bound(), el))
    const clamped = Math.min(props.max, Math.max(props.min, n))
    draft.value = fmt(clamped)
    emit('update:modelValue', clamped)
    return
  }
  draft.value = fmt(n)
  emit('update:modelValue', n)
}
</script>

<template>
  <div class="rn">
    <input
      class="range"
      type="range"
      :min="min"
      :max="max"
      :step="step"
      :value="modelValue"
      @input="onSlide"
    />
    <input
      v-model="draft"
      class="num"
      type="text"
      inputmode="decimal"
      spellcheck="false"
      @focus="typing = true"
      @blur="commit($event.target as HTMLInputElement)"
      @keydown.enter="($event.target as HTMLInputElement).blur()"
    />
    <span v-if="unit" class="unit">{{ unit }}</span>
    <Teleport to="body">
      <div v-if="tip" class="rn-tip" :style="{ left: `${tip.x}px`, top: `${tip.y}px` }">
        {{ tip.text }}
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.rn {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 9px;
}

.range {
  flex: 1;
  min-width: 40px;
  -webkit-appearance: none;
  appearance: none;
  height: 3px;
  border-radius: 2px;
  background: rgba(255, 255, 255, 0.15);
  outline: none;
}

.range::-webkit-slider-thumb {
  -webkit-appearance: none;
  width: 12px;
  height: 12px;
  border-radius: 50%;
  background: #dcdcd8;
  cursor: pointer;
  border: none;
}

.num {
  width: 52px;
  flex: none;
  height: 24px;
  box-sizing: border-box;
  padding: 0 6px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.82);
  font-size: 11.5px;
  font-family: inherit;
  font-variant-numeric: tabular-nums;
  text-align: right;
  outline: none;
}

.num:focus {
  border-color: rgba(127, 212, 255, 0.5);
}

.unit {
  flex: none;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.34);
}

/* 与设置页里那些"为什么点不动"的气泡同一套视觉 */
.rn-tip {
  position: fixed;
  transform: translateX(-50%);
  z-index: 60;
  padding: 6px 9px;
  border-radius: 7px;
  background: rgba(26, 27, 32, 0.98);
  border: 1px solid rgba(255, 255, 255, 0.14);
  color: rgba(255, 255, 255, 0.78);
  font-size: 11.5px;
  line-height: 1.5;
  white-space: nowrap;
  pointer-events: none;
  box-shadow: 0 10px 24px rgba(0, 0, 0, 0.5);
}
</style>
