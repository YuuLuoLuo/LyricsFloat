<script setup lang="ts">
/**
 * 开关打开后才有的设置项。
 *
 * 不用 v-if 直接插进去：那样上下行是"跳"一下。这里让容器高度从 0 长到内容高度
 * （grid-template-rows 0fr→1fr），行就被顺滑地挤开，收起来时同样反向挤回去。
 * 收起状态用 visibility:hidden 挡住焦点，键盘不会 Tab 到看不见的控件上。
 */
const props = defineProps<{ show: boolean }>()
</script>

<template>
  <div class="ex" :class="{ on: props.show }">
    <div class="ex-in"><slot /></div>
  </div>
</template>

<style scoped>
.ex {
  display: grid;
  grid-template-rows: 0fr;
  opacity: 0;
  transition:
    grid-template-rows 200ms cubic-bezier(0.22, 0.61, 0.36, 1),
    opacity 150ms ease;
}

.ex.on {
  grid-template-rows: 1fr;
  opacity: 1;
}

.ex-in {
  min-height: 0;
  overflow: hidden;
  visibility: hidden;
  transition: visibility 0s linear 200ms;
}

.ex.on .ex-in {
  visibility: visible;
  transition-delay: 0s;
}

/*
 * 展开区里的提示不要用全局那套 -6px 上边距：
 * 这里上面紧跟的是一行开关（自身没有下边距），负边距会直接压到开关上。
 */
.ex-in :deep(.hint) {
  margin-top: 4px;
}
</style>
