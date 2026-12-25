<script setup lang="ts">
/**
 * 实验性设置里的一行功能：左侧点标题展开/收起描述，右侧放开关或操作按钮。
 *
 * 展开动画复用 `Collapse`（实测高度 + WAAPI height），不用 grid 0fr→1fr。
 * 状态由父组件通过 v-model:open 控制，不写入设置文件。
 */
import Collapse from './Collapse.vue'

const props = defineProps<{
  open: boolean
  title: string
  badge?: string
  /** 标题右侧的额外提示（如「有更新」），用醒目色 */
  updateBadge?: string
}>()

const emit = defineEmits<{ (e: 'update:open', v: boolean): void }>()
</script>

<template>
  <div class="exprow" :class="{ open: props.open }">
    <div class="exprow-head">
      <button
        type="button"
        class="exp-title"
        :aria-expanded="props.open"
        @click="emit('update:open', !props.open)"
      >
        <span class="exp-arrow" aria-hidden="true">▸</span>
        <span class="exp-name">{{ props.title }}</span>
        <span v-if="props.badge" class="exp-badge">{{ props.badge }}</span>
        <span v-if="props.updateBadge" class="exp-badge upd">{{ props.updateBadge }}</span>
      </button>
      <div class="exp-ctl" @click.stop>
        <slot name="ctl" />
      </div>
    </div>
    <Collapse :show="props.open">
      <div class="exp-body">
        <slot />
      </div>
    </Collapse>
  </div>
</template>

<style scoped>
.exprow {
  box-shadow: inset 0 -1px 0 rgba(255, 255, 255, 0.055);
}

.exprow-head {
  display: flex;
  align-items: center;
  gap: 14px;
  min-height: 40px;
}

.exp-title {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 7px;
  height: 30px;
  padding: 0;
  border: none;
  background: none;
  color: rgba(255, 255, 255, 0.82);
  font-family: inherit;
  font-size: 13px;
  text-align: left;
  cursor: pointer;
}

.exp-title:hover {
  color: #fff;
}

.exp-arrow {
  flex: none;
  width: 12px;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.34);
  transition: transform 160ms ease, color 160ms ease;
  transform-origin: 50% 50%;
}

.exprow.open .exp-arrow {
  transform: rotate(90deg);
  color: rgba(127, 212, 255, 0.8);
}

.exp-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.exp-badge {
  flex: none;
  padding: 1px 7px;
  border-radius: 999px;
  background: rgba(127, 212, 255, 0.13);
  color: rgba(166, 227, 255, 0.88);
  font-size: 10.5px;
  line-height: 1.6;
}

.exp-badge.upd {
  background: rgba(255, 176, 80, 0.16);
  color: #ffc27a;
}

.exp-ctl {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
}

.exp-body {
  padding: 0 0 12px 19px;
}

/* 展开区里的说明文案压掉全局下边距，和下一行贴得自然一点 */
.exp-body :deep(.hint) {
  margin: 0 0 8px;
}
</style>
