/**
 * 词板渲染帧率诊断（正式版也常驻，开销可忽略）。
 *
 * 为什么需要：位置同步出问题时日志里有「同步#N」可看，但"游戏里歌词面板掉帧"
 * 这类问题卡在画面合成/上屏层，日志里一片正常。这里在词板窗口里挂一路 rAF
 * 帧间隔统计 + 可见性/焦点变化，异常时才记，正常时 1 分钟一行基线：
 *
 * - `渲染 掉帧 帧率=… 最慢=…ms 慢帧=n/m vis=… focus=…`：整窗渲染在掉帧；
 * - `渲染 恢复 …`：从掉帧中恢复；
 * - `渲染 正常 …`：每分钟一行心跳基线；
 * - `渲染 rAF 停摆 …ms vis=…`：rAF 不跑了（被遮挡降频/挂起/主线程卡死），
 *   由独立的 1s 定时器兜底记录 —— rAF 停了的话帧率统计自己也停了；
 * - `渲染 状态 …`：页面可见性、窗口焦点变化。
 *
 * 判读：帧率掉 + `vis=hidden` → 被当成遮挡降频；帧率掉但 vis=visible →
 * 渲染/合成资源不足（GPU 进程退化、软件合成、游戏抢占等），再结合"最慢帧"
 * 看是持续低帧还是周期性长卡。
 */
import { logLine } from './bridge'

/** 统计窗口：每 2 秒结算一次 */
const STATS_MS = 2000
/** 低于这个帧率算掉帧 */
const SLOW_FPS = 50
/** 单帧间隔超过这个值算一次慢帧（正常 60Hz 是 16.7ms，掉一帧 33ms 不算） */
const SLOW_GAP_MS = 40
/** 连续掉帧时最多多久记一行，避免刷屏 */
const ANOMALY_INTERVAL_MS = 4000
/** 正常情况下的心跳间隔 */
const HEARTBEAT_MS = 60_000
/** rAF 超过这么久没来就算停摆 */
const STALL_MS = 1500
/** 停摆日志最多多久记一行 */
const STALL_INTERVAL_MS = 4000

export function startFrameDiag(): () => void {
  let stopped = false
  let raf = 0
  let timer = 0

  let winStart = performance.now()
  let lastFrame = winStart
  let lastRafAt = winStart
  let frames = 0
  let slowFrames = 0
  let maxGap = 0

  let bad = false
  let lastAnomalyAt = 0
  let lastHeartbeatAt = winStart
  let lastStallAt = 0

  const state = (): string =>
    `vis=${document.visibilityState} focus=${document.hasFocus() ? 1 : 0} dpr=${(window.devicePixelRatio || 1).toFixed(2)}`

  function resetWindow(now: number): void {
    winStart = now
    lastFrame = now
    frames = 0
    slowFrames = 0
    maxGap = 0
  }

  function flush(now: number): void {
    const el = now - winStart
    if (el < STATS_MS) return
    const fps = (frames * 1000) / el
    const badNow = fps < SLOW_FPS || slowFrames > 0
    if (badNow) {
      if (now - lastAnomalyAt >= ANOMALY_INTERVAL_MS) {
        lastAnomalyAt = now
        void logLine(
          'WARN',
          `渲染 掉帧 帧率=${fps.toFixed(1)} 最慢=${Math.round(maxGap)}ms 慢帧=${slowFrames}/${frames} ${state()}`,
        )
      }
      bad = true
    } else {
      if (bad) {
        bad = false
        lastAnomalyAt = 0
        void logLine(
          'INFO',
          `渲染 恢复 帧率=${fps.toFixed(1)} 最慢=${Math.round(maxGap)}ms ${state()}`,
        )
      }
      if (now - lastHeartbeatAt >= HEARTBEAT_MS) {
        lastHeartbeatAt = now
        void logLine(
          'INFO',
          `渲染 正常 帧率=${fps.toFixed(1)} 最慢=${Math.round(maxGap)}ms ${state()}`,
        )
      }
    }
    resetWindow(now)
  }

  function frame(): void {
    if (stopped) return
    raf = requestAnimationFrame(frame)
    const now = performance.now()
    lastRafAt = now
    const gap = now - lastFrame
    lastFrame = now
    // 停摆恢复后的第一帧是个巨型间隔，不算慢帧，直接开新窗口
    if (gap > STALL_MS) {
      resetWindow(now)
      return
    }
    frames++
    if (gap > maxGap) maxGap = gap
    if (gap >= SLOW_GAP_MS) slowFrames++
    flush(now)
  }

  // rAF 停了的话帧统计不再运行，靠定时器兜底记"停摆"
  timer = window.setInterval(() => {
    const now = performance.now()
    const gap = now - lastRafAt
    if (gap >= STALL_MS && now - lastStallAt >= STALL_INTERVAL_MS) {
      lastStallAt = now
      void logLine('WARN', `渲染 rAF 停摆 ${Math.round(gap)}ms ${state()}`)
    }
  }, 1000)

  const logState = (what: string): void => {
    void logLine('INFO', `渲染 状态 ${what} ${state()}`)
  }
  const onVis = (): void => logState('visibilitychange')
  const onFocus = (): void => logState('focus')
  const onBlur = (): void => logState('blur')
  document.addEventListener('visibilitychange', onVis)
  window.addEventListener('focus', onFocus)
  window.addEventListener('blur', onBlur)

  raf = requestAnimationFrame(frame)

  return () => {
    stopped = true
    cancelAnimationFrame(raf)
    clearInterval(timer)
    document.removeEventListener('visibilitychange', onVis)
    window.removeEventListener('focus', onFocus)
    window.removeEventListener('blur', onBlur)
  }
}
