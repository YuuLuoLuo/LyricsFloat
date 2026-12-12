<script setup lang="ts">
/**
 * 游戏模式的那组开关（全局用一份，每个标记程序也可以各用一份）。
 *
 * `opts` 直接就是设置里的对象，改动即生效：全局传 `settings.game`，
 * 单个程序传 `g.over`。做成组件是为了两处长得完全一样 ——
 * 以前只有全局一份，加了"按程序覆盖"后如果各写一遍，两边很快就会走样。
 */
import Collapse from './Collapse.vue'
import RangeNum from './RangeNum.vue'
import type { GameOverrides } from '../core/store'

const props = defineProps<{
  opts: GameOverrides
  /** 这些开关要依赖的其它设置（决定某些项现在有没有意义），默认都成立 */
  mediaReady?: boolean
  infoReady?: boolean
  bgReady?: boolean
}>()
</script>

<template>
  <div class="swrow">
    <label class="switch">
      <span>自动锁定</span>
      <input v-model="props.opts.autoLock" type="checkbox" />
      <i></i>
    </label>
    <label class="switch" :class="{ dis: !props.bgReady }">
      <span>隐藏背景</span>
      <input v-model="props.opts.hideBg" type="checkbox" :disabled="!props.bgReady" />
      <i></i>
    </label>
  </div>
  <div class="swrow">
    <label class="switch" :class="{ dis: !props.infoReady }">
      <span>隐藏歌曲信息</span>
      <input v-model="props.opts.hideInfo" type="checkbox" :disabled="!props.infoReady" />
      <i></i>
    </label>
    <label class="switch" :class="{ dis: !props.mediaReady }">
      <span>禁用媒体控件</span>
      <input v-model="props.opts.disableMedia" type="checkbox" :disabled="!props.mediaReady" />
      <i></i>
    </label>
    <label class="switch">
      <span>暂停音频可视化</span>
      <input v-model="props.opts.pauseViz" type="checkbox" />
      <i></i>
    </label>
    <label class="switch">
      <span>关闭任务栏歌词</span>
      <input v-model="props.opts.hideTray" type="checkbox" />
      <i></i>
    </label>
  </div>

  <Collapse :show="props.opts.hideInfo && !!props.infoReady">
    <div class="swrow">
      <label class="switch">
        <span>隐藏封面</span>
        <input v-model="props.opts.hideCover" type="checkbox" />
        <i></i>
      </label>
      <label class="switch">
        <span>隐藏文本</span>
        <input v-model="props.opts.hideText" type="checkbox" />
        <i></i>
      </label>
    </div>
  </Collapse>

  <div class="oprow">
    <label class="switch opmain">
      <span>词板不透明度</span>
      <input v-model="props.opts.opacityOn" type="checkbox" />
      <i></i>
    </label>
    <Collapse :show="props.opts.opacityOn">
      <div class="opctl">
        <RangeNum v-model="props.opts.opacity" :min="1" :max="255" :step="1" />
      </div>
    </Collapse>
  </div>
</template>

<style scoped>
/*
 * 开关和两列排布的样式是从设置页那份抄过来的：
 * scoped 样式不会漏进子组件，而设置页那份只作用于它自己的模板。
 * 改动时两边要一起改（外观以设置页为准）。
 */
.swrow {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px 26px;
  margin-bottom: 12px;
}

.switch {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12.5px;
  color: rgba(255, 255, 255, 0.62);
  cursor: pointer;
  position: relative;
  gap: 10px;
  white-space: nowrap;
}

.switch > span {
  overflow: hidden;
  text-overflow: ellipsis;
}

.switch.dis {
  opacity: 0.45;
}

.switch input {
  position: absolute;
  opacity: 0;
  pointer-events: none;
}

.switch i {
  width: 34px;
  height: 19px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.14);
  position: relative;
  transition: background 160ms ease;
  flex: none;
}

.switch i::after {
  content: '';
  position: absolute;
  top: 2px;
  left: 2px;
  width: 15px;
  height: 15px;
  border-radius: 50%;
  background: #fff;
  transition: transform 160ms ease;
}

.switch input:checked + i {
  background: rgba(127, 212, 255, 0.62);
}

.switch input:checked + i::after {
  transform: translateX(15px);
}

/* 上边距给的是"上一行"的间隔：上面常常是个 Collapse（隐藏封面/隐藏文本），
   它收起时高度为 0、展开时内部最后一行的下边距又被清掉，
   两种情况下都只剩这一层边距能撑开距离。 */
.oprow {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 12px;
}

.opctl {
  display: flex;
  align-items: center;
  gap: 10px;
}
</style>
