/**
 * 面板 / 任务栏的「开关」落地。
 *
 * 词板窗口是长驻进程，但它不一定活着：全屏游戏（或无边框全屏）盖住它的时候，
 * WebView2 会把这个被遮挡窗口里的定时器降频甚至挂起 —— 设置页里把
 * 「启用歌词面板」关掉，靠 900ms 一次的跨窗口同步可能十几秒都不生效，
 * 用户看到的就是「开关关了、歌词还在画」。
 *
 * 所以**设置页改完自己直接调 Rust**：它就在前台，JS 一定是活的。
 * 词板窗口那边的 watcher 保留，两边都调也不会打架（设置是幂等的）。
 */
import { settings, gameOpt, runtime } from './store'
import { isTauri, boardEnabledChanged, setBoardParked, traySetEnabled, vizConfigure } from './bridge'

/** 可视化配置。词板窗口和设置页共用这一份，别再各拼一遍 */
export function vizCfg(forceOff = false) {
  const v = settings.viz
  return {
    // 没有曲目时也停掉采集：词板都没歌，一条跟着系统音效跳的线没有意义
    enabled: !forceOff && v.on && settings.board.on && !!runtime.trackTitle,
    pauseInGame: gameOpt('pauseViz'),
    bands: v.waveBands,
    // 柱状图就是频谱柱：低频在左，看着像播放器上的那种电平条
    spectrum: true,
    soft: v.smooth === 'soft',
  }
}

/** 歌词面板总开关：关掉＝立刻收窗（连音频采集一起停），开＝放回来 */
export async function applyBoardOn(on: boolean): Promise<void> {
  if (!isTauri) return
  await vizConfigure(vizCfg(!on))
  // 打开总开关时如果无播放且开着「无播放时关闭词板」，保持停放（不把示例文本放出来）
  const park = !on || (settings.behavior.hideWhenIdle && !runtime.trackTitle)
  // 先告诉 Rust 总开关状态（它也会按无播放保持隐藏），再落地停放，避免先闪一下窗口
  await boardEnabledChanged(on)
  await setBoardParked(park)
}

/** 任务栏歌词总开关：关掉＝拆掉原生窗口释放内存，开＝重建并摆回去 */
export async function applyTrayOn(on: boolean): Promise<void> {
  if (!isTauri) return
  await traySetEnabled(on)
}

/** 任务栏歌词完整配置（样式 + 几何 + 歌词展示开关）；词板与设置页共用 */
export function trayCfgNow() {
  const t = settings.tray
  return {
    enabled: t.on,
    maxWidth: t.maxWidth,
    pad: t.padX,
    minWidth: t.minWidth,
    autoAvoid: t.autoAvoid,
    position: t.position,
    offsetX: t.offsetX,
    offsetY: 0,
    debug: t.debug,
    hideIdle: t.hideIdle,
    pauseHide: t.pauseHide,
    pauseDelayMs: t.pauseDelaySec * 1000,
    fontFamily: t.fontFamily,
    fontSize: t.fontSize,
    fontWeight: t.fontWeight,
    color: t.color,
    backdrop: t.backdrop,
    backdropColor: t.backdropColor,
    backdropHover: t.backdropHover,
    backdropOpacity: t.backdropOpacity,
    align: t.align,
    scroll: t.scroll,
    anim: t.anim,
    animDir: t.animDir,
    lines: t.lines,
    cover: t.cover,
    coverSide: t.coverSide,
    infoPos: t.infoPos,
    media: t.media,
    showLyric: t.showLyric,
    showTitle: t.showTitle,
    showArtist: t.showArtist,
    noLyric: t.noLyric,
    transSecond: t.transSecond,
    colorMode: t.colorMode,
  }
}
