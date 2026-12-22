<script setup lang="ts">
/**
 * 通用下拉选择器 —— 交互和「字体」那个一致：点开是一个浮层，默认带搜索框。
 *
 * 选项很短（如时长单位、编码）时传 `:searchable="false"` 去掉搜索框，
 * 只留选项列表。用 Teleport 挂到 body 上，避免被滚动容器裁掉；
 * 只负责"选一个值"，选中后把值抛出去、自己关掉，不关心调用方拿它做什么。
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'

export interface PickItem {
  value: string
  label: string
  /** 右侧的灰色补充信息（这里放窗口标题） */
  hint?: string
}

const props = withDefaults(
  defineProps<{
    /** 触发器上显示的文字 */
    label: string
    items: PickItem[]
    /** 面板最底下那一项（比如「从文件选择…」）；留空则不显示 */
    footer?: string
    placeholder?: string
    /** 空列表时的提示 */
    empty?: string
    /** 是否显示搜索框（默认显示；选项很少时可关掉） */
    searchable?: boolean
  }>(),
  { footer: '', placeholder: '搜索…', empty: '没有可选项', searchable: true },
)

const emit = defineEmits<{
  (e: 'pick', value: string): void
  (e: 'footer'): void
}>()

const open = ref(false)
const query = ref('')
const trigger = ref<HTMLButtonElement | null>(null)
const popup = ref<HTMLElement | null>(null)
const search = ref<HTMLInputElement | null>(null)
const active = ref(0)
const geo = ref({ top: 0, left: 0, width: 0, up: false })

const matched = computed(() => {
  const k = query.value.trim().toLowerCase()
  if (!k) return props.items
  return props.items.filter(
    (it) =>
      it.label.toLowerCase().includes(k) ||
      (it.hint ?? '').toLowerCase().includes(k) ||
      it.value.toLowerCase().includes(k),
  )
})

function place(): void {
  const el = trigger.value
  if (!el) return
  const r = el.getBoundingClientRect()
  const H = 320
  const below = window.innerHeight - r.bottom
  const up = below < H && r.top > below
  geo.value = {
    top: up ? r.top - 6 : r.bottom + 6,
    left: r.left,
    width: Math.max(240, r.width),
    up,
  }
}

function openNow(): void {
  place()
  open.value = true
  query.value = ''
  active.value = 0
  void nextTick(() => {
    if (props.searchable) search.value?.focus()
    else popup.value?.focus()
  })
}

function close(): void {
  open.value = false
}

function toggle(): void {
  if (open.value) close()
  else openNow()
}

function choose(it: PickItem): void {
  emit('pick', it.value)
  close()
}

function onFooter(): void {
  close()
  emit('footer')
}

function move(step: number): void {
  if (!matched.value.length) return
  active.value = Math.min(matched.value.length - 1, Math.max(0, active.value + step))
}

function onKey(e: KeyboardEvent): void {
  if (!open.value) {
    if (e.key === 'Enter' || e.key === 'ArrowDown') {
      e.preventDefault()
      openNow()
    }
    return
  }
  if (e.key === 'Escape') {
    e.preventDefault()
    close()
  } else if (e.key === 'ArrowDown') {
    e.preventDefault()
    move(1)
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    move(-1)
  } else if (e.key === 'Enter') {
    e.preventDefault()
    const it = matched.value[active.value]
    if (it) choose(it)
  }
}

function onDocDown(e: PointerEvent): void {
  if (!open.value) return
  const t = e.target as Node
  if (popup.value?.contains(t) || trigger.value?.contains(t)) return
  close()
}

function onViewportChange(): void {
  if (open.value) place()
}

watch(query, () => {
  active.value = 0
})

onMounted(() => {
  window.addEventListener('pointerdown', onDocDown, true)
  window.addEventListener('resize', onViewportChange)
  window.addEventListener('scroll', onViewportChange, true)
})

onBeforeUnmount(() => {
  window.removeEventListener('pointerdown', onDocDown, true)
  window.removeEventListener('resize', onViewportChange)
  window.removeEventListener('scroll', onViewportChange, true)
})
</script>

<template>
  <div class="pk">
    <button
      ref="trigger"
      type="button"
      class="trigger"
      :class="{ open }"
      :title="label"
      @click="toggle"
      @keydown="onKey"
    >
      <span class="name">{{ label }}</span>
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
        <path d="M7 10l5 5 5-5" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
    </button>

    <Teleport to="body">
      <div
        v-if="open"
        ref="popup"
        class="pop"
        tabindex="-1"
        :class="{ up: geo.up }"
        :style="{ top: `${geo.top}px`, left: `${geo.left}px`, width: `${geo.width}px` }"
        @keydown="onKey"
      >
        <div v-if="props.searchable" class="search">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
            <circle cx="11" cy="11" r="6.2" />
            <path d="M15.6 15.6L20 20" stroke-linecap="round" />
          </svg>
          <input
            ref="search"
            v-model="query"
            type="text"
            :placeholder="placeholder"
            spellcheck="false"
            @keydown="onKey"
          />
        </div>

        <div class="list">
          <button
            v-for="(it, i) in matched"
            :key="it.value"
            type="button"
            class="opt"
            :class="{ act: i === active }"
            :title="it.value"
            @click="choose(it)"
            @pointerenter="active = i"
          >
            <span class="opt-name">{{ it.label }}</span>
            <span v-if="it.hint" class="opt-hint">{{ it.hint }}</span>
          </button>
          <div v-if="!matched.length" class="empty">{{ empty }}</div>
        </div>

        <button v-if="footer" type="button" class="foot" @click="onFooter">{{ footer }}</button>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.pk {
  flex: 1;
  min-width: 0;
}

.trigger {
  width: 100%;
  height: 28px;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 0 8px;
  border-radius: 7px;
  border: 1px solid rgba(255, 255, 255, 0.11);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.84);
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  text-align: left;
}

.trigger:hover,
.trigger.open {
  background: rgba(255, 255, 255, 0.09);
  border-color: rgba(255, 255, 255, 0.2);
}

.trigger .name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.trigger svg {
  width: 14px;
  height: 14px;
  flex: none;
  opacity: 0.6;
  transition: transform 140ms ease;
}

.trigger.open svg {
  transform: rotate(180deg);
}

.pop {
  position: fixed;
  z-index: 900;
  display: flex;
  flex-direction: column;
  max-height: 320px;
  border-radius: 10px;
  background: rgba(30, 32, 39, 0.985);
  box-shadow:
    0 0 0 1px rgba(255, 255, 255, 0.1),
    0 18px 46px rgba(0, 0, 0, 0.6);
  overflow: hidden;
  outline: none;
  animation: pop-in 120ms ease;
}

.pop.up {
  transform: translateY(-100%);
}

@keyframes pop-in {
  from {
    opacity: 0;
    transform: translateY(-4px) scale(0.99);
  }
}

.search {
  flex: none;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 8px 10px;
  box-shadow: inset 0 -1px 0 rgba(255, 255, 255, 0.07);
}

.search svg {
  width: 13px;
  height: 13px;
  flex: none;
  color: rgba(255, 255, 255, 0.34);
}

.search input {
  flex: 1;
  min-width: 0;
  height: 22px;
  border: none;
  outline: none;
  background: transparent;
  color: #fff;
  font-size: 12px;
  font-family: inherit;
}

.search input::placeholder {
  color: rgba(255, 255, 255, 0.28);
}

.list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 4px;
}

.list::-webkit-scrollbar {
  width: 9px;
}

.list::-webkit-scrollbar-thumb {
  background: rgba(255, 255, 255, 0.16);
  border-radius: 5px;
  border: 2px solid transparent;
  background-clip: padding-box;
}

.opt {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 10px;
  height: 30px;
  padding: 0 8px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: rgba(255, 255, 255, 0.78);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
  text-align: left;
}

.opt.act {
  background: rgba(255, 255, 255, 0.08);
}

.opt-name {
  flex: none;
  max-width: 50%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.opt-hint {
  flex: 1;
  min-width: 0;
  text-align: right;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.empty {
  padding: 18px 10px;
  text-align: center;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.32);
}

.foot {
  flex: none;
  height: 32px;
  padding: 0 10px;
  border: none;
  background: transparent;
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.07);
  color: #9fdcff;
  font-family: inherit;
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}

.foot:hover {
  background: rgba(127, 212, 255, 0.1);
}
</style>
