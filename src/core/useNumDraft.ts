import { ref, watch } from 'vue'

/**
 * 「手填数字」设置项的草稿。
 *
 * 直接把 `<input>` 绑到 settings 上会被跨窗口同步拽回去：另一个窗口 900ms 一次的
 * pullSettings 会拿 localStorage 里的旧值覆盖内存，输入到一半就被打回原数字。
 * 所以草稿留在本地，只在失焦 / 回车（change）时才收敛写回 settings 并落盘。
 *
 * 软件里凡是"用户手填一个整数"的地方都走这个（歌词面板的隐藏延迟、
 * 任务栏歌词的隐藏延迟……），别再各写一份定值+收敛+watch。
 */
export function useNumDraft(opts: {
  /** 读当前值 */
  get: () => number
  /** 写回（一般顺手 saveSettings） */
  set: (v: number) => void
  min: number
  max: number
}) {
  const draft = ref(String(opts.get()))

  // 外部改了值（另一个窗口 / 导入 / 恢复默认）时同步草稿，但不要打断正在输入的内容
  watch(opts.get, (v) => {
    if (String(v) !== draft.value) draft.value = String(v)
  })

  /** 输入过程中只动草稿，不写回 */
  function onInput(e: Event): void {
    draft.value = (e.target as HTMLInputElement).value
  }

  /** 失焦 / 回车：收敛到 [min, max] 的整数，写回并落盘 */
  function onChange(e: Event): void {
    const el = e.target as HTMLInputElement
    const raw = Number(el.value)
    const cur = opts.get()
    const v =
      Number.isFinite(raw) && raw > 0
        ? Math.min(opts.max, Math.max(opts.min, Math.round(raw)))
        : cur
    opts.set(v)
    draft.value = String(v)
    el.value = String(v)
  }

  return { draft, onInput, onChange }
}
