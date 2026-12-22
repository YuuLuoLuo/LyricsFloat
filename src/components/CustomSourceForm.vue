<script setup lang="ts">
/**
 * 自定义在线词源的添加 / 编辑弹窗。
 *
 * 表单里是「搜索 URL → JSON 路径 → 歌词 URL」三组配置，底部带一个「测试」区：
 * 用示例歌曲真实跑一遍搜索 + 取最佳候选歌词，把实际请求地址、候选和歌词预览
 * 都摆出来，失败时指出卡在哪一步。
 */
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import AppPicker from './AppPicker.vue'
import type { CustomHeader, CustomSourceConfig } from '../core/store'
import { customSourceTest, isTauri } from '../core/bridge'
import type { CustomTestResult } from '../core/bridge'

const props = defineProps<{
  initial?: { name: string; config: CustomSourceConfig } | null
  songTitle: string
  songArtist: string
  songDuration: number
}>()

const emit = defineEmits<{
  (e: 'close'): void
  (e: 'save', name: string, config: CustomSourceConfig): void
}>()

function blank(): CustomSourceConfig {
  return {
    searchUrl: '',
    searchHeaders: [],
    listPath: '',
    idPath: '',
    titlePath: '',
    artistPath: '',
    durationPath: '',
    durationUnit: 'ms',
    lyricUrl: '',
    lyricPath: '',
    lyricEncoding: 'utf-8',
    lyricDecode: 'none',
    unescape: false,
  }
}

const name = ref(props.initial?.name ?? '')
const cfg = reactive<CustomSourceConfig>(
  props.initial ? JSON.parse(JSON.stringify(props.initial.config)) : blank(),
)
const formError = ref('')

/* 选项都很短，用软件统一的下拉样式（无搜索框），不用浏览器原生 select */
const DURATION_ITEMS = [
  { value: 'ms', label: '毫秒（ms）' },
  { value: 's', label: '秒（s）' },
]
const ENCODING_ITEMS = [
  { value: 'utf-8', label: 'UTF-8' },
  { value: 'gbk', label: 'GBK' },
]
const DECODE_ITEMS = [
  { value: 'none', label: '不处理' },
  { value: 'base64', label: 'Base64（先解码再按文本编码读）' },
]
const unitLabel = computed(
  () => DURATION_ITEMS.find((x) => x.value === cfg.durationUnit)?.label ?? '毫秒（ms）',
)
const encodingLabel = computed(
  () => ENCODING_ITEMS.find((x) => x.value === cfg.lyricEncoding)?.label ?? 'UTF-8',
)
const decodeLabel = computed(
  () => DECODE_ITEMS.find((x) => x.value === cfg.lyricDecode)?.label ?? '不处理',
)

/** 测试用的示例歌曲，默认填当前正在播放的 */
const testTitle = ref(props.songTitle)
const testArtist = ref(props.songArtist)
const testDuration = ref(props.songDuration > 0 ? Math.round(props.songDuration) : 0)
const testing = ref(false)
const testResult = ref<CustomTestResult | null>(null)
const testLocalError = ref('')

const STAGE_LABEL: Record<string, string> = {
  input: '示例歌曲',
  url: '地址',
  http: '搜索请求',
  json: '搜索响应 JSON',
  list: '候选列表路径',
  empty: '候选结果',
  'lyric-http': '歌词请求',
  'lyric-json': '歌词响应 JSON',
  'lyric-path': '歌词路径',
  base64: 'Base64 解码',
  content: '歌词内容',
  panic: '内部错误',
}

function addHeader(): void {
  if (cfg.searchHeaders.length >= 16) return
  cfg.searchHeaders.push({ name: '', value: '' })
}

function removeHeader(i: number): void {
  cfg.searchHeaders.splice(i, 1)
}

function snapshot(): CustomSourceConfig {
  const headers: CustomHeader[] = []
  for (const h of cfg.searchHeaders) {
    const hn = h.name.trim()
    if (!hn) continue
    headers.push({ name: hn, value: h.value.trim() })
  }
  return {
    searchUrl: cfg.searchUrl.trim(),
    searchHeaders: headers,
    listPath: cfg.listPath.trim(),
    idPath: cfg.idPath.trim(),
    titlePath: cfg.titlePath.trim(),
    artistPath: cfg.artistPath.trim(),
    durationPath: cfg.durationPath.trim(),
    durationUnit: cfg.durationUnit === 's' ? 's' : 'ms',
    lyricUrl: cfg.lyricUrl.trim(),
    lyricPath: cfg.lyricPath.trim(),
    lyricEncoding: cfg.lyricEncoding === 'gbk' ? 'gbk' : 'utf-8',
    lyricDecode: cfg.lyricDecode === 'base64' ? 'base64' : 'none',
    unescape: cfg.unescape === true,
  }
}

function validate(): string {
  if (!name.value.trim()) return '先填一个词源名称'
  const c = snapshot()
  if (!/^https?:\/\//i.test(c.searchUrl)) return '搜索 URL 必须以 http:// 或 https:// 开头'
  if (!/\{q\}/.test(c.searchUrl)) return '搜索 URL 里缺少 {q} 占位符（歌名）'
  if (!/^https?:\/\//i.test(c.lyricUrl)) return '歌词 URL 必须以 http:// 或 https:// 开头'
  if (!/\{id\}/.test(c.lyricUrl)) return '歌词 URL 里缺少 {id} 占位符（候选的 id）'
  return ''
}

async function runTest(): Promise<void> {
  if (testing.value) return
  testLocalError.value = ''
  testResult.value = null
  if (!testTitle.value.trim()) {
    testLocalError.value = '先填一个示例歌名'
    return
  }
  if (!isTauri) {
    testLocalError.value = '浏览器预览里不能联网测试，打包后可用'
    return
  }
  testing.value = true
  try {
    const r = await customSourceTest(
      name.value.trim() || '自定义',
      snapshot(),
      testTitle.value.trim(),
      testArtist.value.trim(),
      Number(testDuration.value) || 0,
    )
    if (!r) testLocalError.value = '测试失败：没有收到返回结果'
    else testResult.value = r
  } catch (err) {
    testLocalError.value = `测试失败：${String(err)}`
  } finally {
    testing.value = false
  }
}

function save(): void {
  const err = validate()
  if (err) {
    formError.value = err
    return
  }
  formError.value = ''
  emit('save', name.value.trim().slice(0, 60), snapshot())
}

function onKey(e: KeyboardEvent): void {
  if (e.key === 'Escape') {
    e.stopPropagation()
    emit('close')
  }
}

/* 点遮罩关闭：必须在遮罩上按下并抬起才算。
   在输入框里拖选文本不小心拖到弹窗外松开时，click 的目标会变成遮罩，
   只判断 click.self 会误关弹窗。 */
const maskDown = ref(false)
function onMaskDown(): void {
  maskDown.value = true
}
function onMaskUp(): void {
  if (maskDown.value) emit('close')
  maskDown.value = false
}
function onAnyUp(): void {
  maskDown.value = false
}

/* 标题栏拖动弹窗 */
const panel = ref<HTMLElement | null>(null)
const pos = ref<{ left: number; top: number } | null>(null)
const dragging = ref(false)
let dragDx = 0
let dragDy = 0

function startDrag(e: MouseEvent): void {
  if (e.button !== 0) return
  if ((e.target as HTMLElement).closest('button')) return
  const el = panel.value
  if (!el) return
  e.preventDefault()
  const r = el.getBoundingClientRect()
  pos.value = { left: r.left, top: r.top }
  dragDx = e.clientX - r.left
  dragDy = e.clientY - r.top
  dragging.value = true
  window.addEventListener('mousemove', onDragMove)
  window.addEventListener('mouseup', endDrag)
}

function onDragMove(e: MouseEvent): void {
  const el = panel.value
  if (!el) return
  const w = el.offsetWidth
  // 整宽留在屏内，纵向至少让标题栏留在屏内
  const maxL = Math.max(0, window.innerWidth - w)
  const maxT = Math.max(0, window.innerHeight - 44)
  pos.value = {
    left: Math.min(maxL, Math.max(0, e.clientX - dragDx)),
    top: Math.min(maxT, Math.max(0, e.clientY - dragDy)),
  }
}

function endDrag(): void {
  dragging.value = false
  window.removeEventListener('mousemove', onDragMove)
  window.removeEventListener('mouseup', endDrag)
}

onMounted(() => {
  window.addEventListener('keydown', onKey)
  window.addEventListener('mouseup', onAnyUp)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey)
  window.removeEventListener('mouseup', onAnyUp)
  endDrag()
})
</script>

<template>
  <div class="csf-mask" @mousedown.self="onMaskDown" @mouseup.self="onMaskUp">
    <div
      ref="panel"
      class="csf-panel"
      :class="{ dragging }"
      :style="pos ? { position: 'fixed', left: `${pos.left}px`, top: `${pos.top}px` } : undefined"
      role="dialog"
      aria-modal="true"
      aria-label="自定义在线词源"
    >
      <div class="csf-head" @mousedown="startDrag">
        <span class="csf-title">{{ props.initial ? '编辑自定义词源' : '添加自定义词源' }}</span>
        <button type="button" class="csf-x" title="关闭" @click="emit('close')">✕</button>
      </div>

      <div class="csf-body">
        <div class="csf-field">
          <label class="csf-lbl">名称</label>
          <input v-model="name" class="csf-in" type="text" maxlength="60" placeholder="显示在词源列表里的名字，例如「自建接口」" />
        </div>

        <div class="csf-h">搜索</div>
        <div class="csf-field">
          <label class="csf-lbl">搜索 URL</label>
          <input
            v-model="cfg.searchUrl"
            class="csf-in mono"
            type="text"
            spellcheck="false"
            placeholder="https://example.com/api/search?q={q}&artist={artist}"
          />
          <p class="csf-tip">
            占位符：<code>{q}</code> 歌名、<code>{artist}</code> 歌手（都会做 URL 编码），<code>{duration}</code> 秒数（未知时为空）。必须是 http/https。
          </p>
        </div>

        <div class="csf-field">
          <div class="csf-lblrow">
            <label class="csf-lbl">请求头（可选）</label>
            <button type="button" class="csf-mini" @click="addHeader">＋ 添加</button>
          </div>
          <p class="csf-tip">搜索和取歌词都会带上这些请求头。Cookie 会被忽略，换行会被去掉。</p>
          <div v-for="(h, i) in cfg.searchHeaders" :key="i" class="csf-hrow">
            <input v-model="h.name" class="csf-in hname mono" type="text" placeholder="Referer" spellcheck="false" />
            <input v-model="h.value" class="csf-in mono" type="text" placeholder="https://..." spellcheck="false" />
            <button type="button" class="csf-del" title="删除这条请求头" @click="removeHeader(i)">✕</button>
          </div>
        </div>

        <div class="csf-grid">
          <div class="csf-field">
            <label class="csf-lbl">候选列表路径</label>
            <input v-model="cfg.listPath" class="csf-in mono" type="text" spellcheck="false" placeholder="result.songs（留空 = 顶层数组）" />
          </div>
          <div class="csf-field">
            <label class="csf-lbl">时长单位</label>
            <AppPicker
              class="csf-picker"
              :label="unitLabel"
              :items="DURATION_ITEMS"
              :searchable="false"
              @pick="cfg.durationUnit = $event === 's' ? 's' : 'ms'"
            />
          </div>
          <div class="csf-field">
            <label class="csf-lbl">id 路径</label>
            <input v-model="cfg.idPath" class="csf-in mono" type="text" spellcheck="false" placeholder="id（取歌词时填进 {id}）" />
          </div>
          <div class="csf-field">
            <label class="csf-lbl">歌名路径</label>
            <input v-model="cfg.titlePath" class="csf-in mono" type="text" spellcheck="false" placeholder="name" />
          </div>
          <div class="csf-field">
            <label class="csf-lbl">歌手路径</label>
            <input v-model="cfg.artistPath" class="csf-in mono" type="text" spellcheck="false" placeholder="ar[0].name" />
          </div>
          <div class="csf-field">
            <label class="csf-lbl">时长路径</label>
            <input v-model="cfg.durationPath" class="csf-in mono" type="text" spellcheck="false" placeholder="dt" />
          </div>
        </div>
        <p class="csf-tip">路径语法只有 <code>a.b[0].c</code>（点号取字段、方括号取数组下标），不支持表达式或脚本。</p>

        <div class="csf-h">歌词</div>
        <div class="csf-field">
          <label class="csf-lbl">歌词 URL</label>
          <input
            v-model="cfg.lyricUrl"
            class="csf-in mono"
            type="text"
            spellcheck="false"
            placeholder="https://example.com/api/lyric?id={id}"
          />
          <p class="csf-tip">占位符：<code>{id}</code>（候选的 id 字段，会做 URL 编码）。</p>
        </div>
        <div class="csf-field">
          <label class="csf-lbl">歌词路径</label>
          <input v-model="cfg.lyricPath" class="csf-in mono" type="text" spellcheck="false" placeholder="lrc.lyric（留空 = 整个响应体就是歌词）" />
        </div>
        <div class="csf-grid">
          <div class="csf-field">
            <label class="csf-lbl">文本编码</label>
            <AppPicker
              class="csf-picker"
              :label="encodingLabel"
              :items="ENCODING_ITEMS"
              :searchable="false"
              @pick="cfg.lyricEncoding = $event === 'gbk' ? 'gbk' : 'utf-8'"
            />
          </div>
          <div class="csf-field">
            <label class="csf-lbl">额外解码</label>
            <AppPicker
              class="csf-picker"
              :label="decodeLabel"
              :items="DECODE_ITEMS"
              :searchable="false"
              @pick="cfg.lyricDecode = $event === 'base64' ? 'base64' : 'none'"
            />
          </div>
        </div>
        <label class="csf-check">
          <input v-model="cfg.unescape" type="checkbox" />
          <span>反转义文本里的 <code>\n</code>、<code>\uXXXX</code> 和 HTML 实体（有些接口会返回二次转义的歌词）</span>
        </label>

        <div class="csf-h">测试</div>
        <div class="csf-song">
          <input v-model="testTitle" class="csf-in" type="text" placeholder="示例歌名" />
          <input v-model="testArtist" class="csf-in" type="text" placeholder="歌手" />
          <input v-model.number="testDuration" class="csf-in dur" type="number" min="0" placeholder="时长" />
          <button type="button" class="csf-mini primary" :disabled="testing" @click="runTest">
            {{ testing ? '测试中…' : '测试' }}
          </button>
        </div>
        <p class="csf-tip">默认填当前正在播放的曲目，可改成想测的歌。会真实请求一次搜索，再取最高分候选的歌词。</p>
        <p v-if="testLocalError" class="csf-msg bad">{{ testLocalError }}</p>
        <div v-if="testResult" class="csf-res" :class="{ bad: !testResult.ok }">
          <div class="csf-res-head">
            {{ testResult.ok ? '测试通过' : `失败在「${STAGE_LABEL[testResult.stage] || testResult.stage}」` }}
          </div>
          <p class="csf-msg">{{ testResult.message }}</p>
          <div v-if="testResult.searchUrl" class="csf-kv">
            <span class="k">搜索 URL</span>
            <code>{{ testResult.searchUrl }}</code>
          </div>
          <div v-if="testResult.lyricUrl" class="csf-kv">
            <span class="k">歌词 URL</span>
            <code>{{ testResult.lyricUrl }}</code>
          </div>
          <template v-if="testResult.candidates.length">
            <div class="csf-kv">
              <span class="k">候选</span>
              <span>解析到 {{ testResult.total }} 条，按分数取前 {{ testResult.candidates.length }} 条</span>
            </div>
            <div class="csf-cands">
              <div v-for="(c, i) in testResult.candidates.slice(0, 5)" :key="i" class="csf-cand">
                <span class="sc">{{ c.score.toFixed(0) }}</span>
                <span class="nm">{{ c.title || '（空）' }}<template v-if="c.artist"> — {{ c.artist }}</template></span>
                <span class="du">{{ c.duration > 1 ? `${c.duration.toFixed(0)}s` : '—' }}</span>
              </div>
            </div>
          </template>
          <template v-if="testResult.ok">
            <div class="csf-kv">
              <span class="k">选中的歌词</span>
              <span>{{ testResult.usedTitle || '（无歌名）' }} — {{ testResult.usedArtist || '（无歌手）' }}，共 {{ testResult.lines }} 行</span>
            </div>
            <pre class="csf-pre">{{ testResult.preview.join('\n') }}</pre>
          </template>
        </div>
      </div>

      <div class="csf-foot">
        <span v-if="formError" class="csf-err">{{ formError }}</span>
        <span class="grow"></span>
        <button type="button" class="csf-mini" @click="emit('close')">取消</button>
        <button type="button" class="csf-mini primary" @click="save">保存</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.csf-mask {
  position: fixed;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  background: rgba(10, 10, 12, 0.6);
  z-index: 60;
}

.csf-panel {
  width: min(600px, calc(100vw - 32px));
  max-height: 88vh;
  display: flex;
  flex-direction: column;
  border-radius: 12px;
  background: #1b1c22;
  box-shadow: 0 18px 48px rgba(0, 0, 0, 0.58), inset 0 0 0 1px rgba(255, 255, 255, 0.08);
  color: rgba(255, 255, 255, 0.86);
}

.csf-head {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 14px 16px 10px;
  cursor: grab;
  user-select: none;
}

.csf-panel.dragging {
  user-select: none;
}

.csf-panel.dragging .csf-head {
  cursor: grabbing;
}

.csf-title {
  font-size: 13.5px;
  color: #fff;
}

.csf-x {
  width: 24px;
  height: 24px;
  border: none;
  border-radius: 6px;
  background: none;
  color: rgba(255, 255, 255, 0.5);
  font-size: 12px;
  cursor: pointer;
}

.csf-x:hover {
  background: rgba(255, 255, 255, 0.08);
  color: #fff;
}

.csf-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 2px 16px 8px;
}

.csf-h {
  margin: 14px 0 8px;
  padding-top: 10px;
  border-top: 1px solid rgba(255, 255, 255, 0.07);
  font-size: 12px;
  color: rgba(166, 227, 255, 0.85);
}

.csf-h:first-of-type {
  border-top: none;
}

.csf-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin-bottom: 9px;
  min-width: 0;
}

.csf-lbl {
  font-size: 11.5px;
  color: rgba(255, 255, 255, 0.56);
}

.csf-lblrow {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.csf-in {
  min-width: 0;
  width: 100%;
  box-sizing: border-box;
  height: 28px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.86);
  font-family: inherit;
  font-size: 12px;
  outline: none;
}

.csf-in.mono,
.csf-kv code,
.csf-pre,
.csf-tip code {
  font-family: Consolas, 'Cascadia Mono', monospace;
}

.csf-in::placeholder {
  color: rgba(255, 255, 255, 0.24);
}

.csf-in:focus {
  border-color: rgba(127, 212, 255, 0.45);
}

.csf-picker {
  flex: none;
  width: 100%;
}

.csf-tip {
  margin: 0;
  font-size: 11px;
  line-height: 1.6;
  color: rgba(255, 255, 255, 0.34);
}

.csf-tip code,
.csf-check code {
  padding: 0 3px;
  border-radius: 3px;
  background: rgba(255, 255, 255, 0.07);
  color: rgba(255, 255, 255, 0.62);
  font-size: 10.5px;
}

.csf-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 0 12px;
}

.csf-hrow {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 4px;
}

.csf-hrow .hname {
  width: 130px;
  flex: none;
}

.csf-del {
  flex: none;
  width: 24px;
  height: 24px;
  border: none;
  border-radius: 6px;
  background: none;
  color: rgba(255, 128, 128, 0.68);
  font-size: 11px;
  cursor: pointer;
}

.csf-del:hover {
  background: rgba(255, 128, 128, 0.12);
  color: #ff9d9d;
}

.csf-check {
  display: flex;
  align-items: flex-start;
  gap: 7px;
  margin: 2px 0 4px;
  font-size: 11.5px;
  line-height: 1.55;
  color: rgba(255, 255, 255, 0.62);
  cursor: pointer;
}

.csf-check input {
  margin-top: 2px;
  accent-color: #7fd4ff;
}

.csf-song {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 5px;
}

.csf-song .csf-in {
  flex: 1;
}

.csf-song .dur {
  flex: none;
  width: 66px;
}

.csf-mini {
  flex: none;
  height: 25px;
  padding: 0 11px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: rgba(255, 255, 255, 0.7);
  font-family: inherit;
  font-size: 11.5px;
  cursor: pointer;
}

.csf-mini:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.csf-mini.primary {
  border-color: rgba(127, 212, 255, 0.45);
  background: rgba(127, 212, 255, 0.18);
  color: #cfeeff;
}

.csf-mini.primary:hover {
  background: rgba(127, 212, 255, 0.28);
  color: #fff;
}

.csf-mini:disabled {
  opacity: 0.45;
  cursor: default;
}

.csf-msg {
  margin: 0 0 6px;
  font-size: 11.5px;
  line-height: 1.6;
  color: rgba(255, 255, 255, 0.62);
  word-break: break-all;
}

.csf-msg.bad {
  color: #ff9d9d;
}

.csf-res {
  margin-top: 8px;
  padding: 9px 10px;
  border-radius: 8px;
  border: 1px solid rgba(127, 212, 255, 0.22);
  background: rgba(127, 212, 255, 0.05);
}

.csf-res.bad {
  border-color: rgba(255, 128, 128, 0.24);
  background: rgba(255, 128, 128, 0.05);
}

.csf-res-head {
  margin-bottom: 5px;
  font-size: 12px;
  color: #a6e3ff;
}

.csf-res.bad .csf-res-head {
  color: #ffadad;
}

.csf-kv {
  display: flex;
  gap: 8px;
  margin-bottom: 4px;
  font-size: 11px;
  line-height: 1.55;
  color: rgba(255, 255, 255, 0.56);
}

.csf-kv .k {
  flex: none;
  width: 62px;
  color: rgba(255, 255, 255, 0.36);
}

.csf-kv code {
  min-width: 0;
  font-size: 10.5px;
  color: rgba(255, 255, 255, 0.66);
  word-break: break-all;
}

.csf-cands {
  margin: 3px 0 6px;
  border-radius: 6px;
  background: rgba(0, 0, 0, 0.16);
}

.csf-cand {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 3px 7px;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.7);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.04);
}

.csf-cand:first-child {
  box-shadow: none;
}

.csf-cand .sc {
  flex: none;
  width: 26px;
  color: rgba(127, 212, 255, 0.85);
  text-align: right;
}

.csf-cand .nm {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.csf-cand .du {
  flex: none;
  color: rgba(255, 255, 255, 0.38);
}

.csf-pre {
  margin: 4px 0 0;
  max-height: 150px;
  overflow: auto;
  padding: 7px 8px;
  border-radius: 6px;
  background: rgba(0, 0, 0, 0.22);
  font-size: 10.5px;
  line-height: 1.55;
  color: rgba(255, 255, 255, 0.7);
  white-space: pre;
}

.csf-foot {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 16px 13px;
  border-top: 1px solid rgba(255, 255, 255, 0.07);
}

.csf-foot .grow {
  flex: 1;
}

.csf-err {
  min-width: 0;
  font-size: 11.5px;
  color: #ff9d9d;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
