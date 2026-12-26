<script setup lang="ts">
import { onBeforeUnmount, onMounted, watch } from 'vue'
import Board from './components/Board.vue'
import { clock } from './core/clock'
import { runtime, settings, pullSettings, saveSettings, vizData, gameOpt } from './core/store'
import { initPlayer, reapplyOffset } from './core/player'
import { initSettingsFile } from './core/persist'
import {
  isTauri,
  gameSetMarked,
  listenNative,
  logLine,
  restorePosition,
  setBoardParked,
  boardSetSuspend,
  setPlayerPin,
  setPlayerPref,
  setAudioProbe,
  setTitleClean,
  ncmConfigure,
  showSelf,
  applyBoard,
  setLocked,
  setAlwaysOnTop,
  vizConfigure,
  trayApply,
  trayLine,
  trayMenuState,
  trayCover,
  trayPlaying,
} from './core/bridge'
import { trayShown, trayKey, trayColor, traySecond, trayTitle, trayArtist } from './core/trayLine'
import { vizCfg, applyBoardOn, applyTrayOn } from './core/panelSync'
import { startFrameDiag } from './core/frameDiag'

/**
 * 调试出口：`--remote-debugging-port` 起来后可以在 CDP 里直接读状态。
 * 只暴露只读引用，不改任何行为；线上留着也无害（词板本来就是个本地浮层）。
 */
;(window as unknown as Record<string, unknown>).__lf = { runtime, settings, clock, vizData }

let raf = 0
let stopFrameDiag: (() => void) | null = null
let vizTimer: ReturnType<typeof setTimeout> | null = null
let trayTimer: ReturnType<typeof setTimeout> | null = null
let offNative: (() => void) | null = null

/**
 * 把可视化开关下发给 Rust。
 *
 * 只在词板窗口做：它是长驻的那个，设置页改完靠 900ms 的 pullSettings 同步过来，
 * 这里再统一推给后端，两边各推一次反而会出现"开关刚开又被另一个窗口关掉"。
 */
function pushViz(): void {
  if (!isTauri) return
  if (vizTimer) clearTimeout(vizTimer)
  vizTimer = setTimeout(() => {
    void vizConfigure(vizCfg())
  }, 200)
}

/**
 * 把任务栏歌词的开关与几何参数下发给 Rust（防抖 200ms）。
 *
 * 只在词板窗口做：它是长驻的那个，设置页改完靠 900ms 的 pullSettings 同步过来，
 * 再统一推给后端；两个窗口各推一次反而会来回打架。
 */
function pushTray(): void {
  if (!isTauri) return
  if (trayTimer) clearTimeout(trayTimer)
  trayTimer = setTimeout(() => {
    const t = settings.tray
    void trayApply({
      // 没歌的时候窗口直接关掉：一个空白的小条没有意义。
      // 「显示范围预览」开着时保留窗口 —— 那时候用户就是要看这个条有多宽、摆在哪。
      // 用户把「无播放时关闭」关掉，就按他说的留着（Rust 侧也不会再藏）。
      enabled: t.on && (t.debug || !t.hideIdle || !!runtime.trackTitle),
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
      // 样式也一起下发：任务栏那条是原生自绘窗口，字体/颜色/对齐都得它自己知道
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
    }).then(() => {
      // 样式下发表里带的是单色，封面取色时那一步会把颜色重置回单色 ——
      // 重新推一次"这一句真正要用的颜色"，顺序就有保证了
      pushTrayLine()
    })
  }, 200)
}

/**
 * 把「当前这一句」推给任务栏窗口（原生自绘，没有 JS，只能由词板窗口喂）。
 *
 * 换句、改字色、改歌词内容都会变；时钟每帧在走，但只有算出来的文本/颜色
 * 真的不一样才会触发调用，所以这里不需要额外节流。
 */
function pushTrayLine(): void {
  if (!isTauri) return
  void trayLine(
    trayShown.value,
    trayKey.value,
    trayColor.value,
    traySecond.value,
    trayTitle.value,
    trayArtist.value,
    runtime.playing,
  )
}

/**
 * 封面：原生窗口只认 RGBA 像素，这里用 canvas 缩到 48×48 再推过去。
 * 同一张封面只解码一次（`coverPushed` 记着上次那串 data URL）。
 */
let coverPushed = ''
async function pushTrayCover(): Promise<void> {
  if (!isTauri) return
  const t = settings.tray
  const src = t.cover ? runtime.trackCover : ''
  if (!src) {
    if (coverPushed) {
      coverPushed = ''
      await trayCover(0, 0, [])
    }
    return
  }
  if (src === coverPushed) return
  const img = new Image()
  await new Promise<void>((res) => {
    img.onload = () => res()
    img.onerror = () => res()
    img.src = src
  })
  if (!img.width || !img.height) return
  const S = 48
  const cv = document.createElement('canvas')
  cv.width = S
  cv.height = S
  const ctx = cv.getContext('2d', { willReadFrequently: true })
  if (!ctx) return
  // 居中裁成正方形，不然非方形封面会被拉扁
  const side = Math.min(img.width, img.height)
  ctx.drawImage(
    img,
    (img.width - side) / 2,
    (img.height - side) / 2,
    side,
    side,
    0,
    0,
    S,
    S,
  )
  const data = ctx.getImageData(0, 0, S, S).data
  coverPushed = src
  await trayCover(S, S, data)
}
let poll: ReturnType<typeof setInterval> | null = null
let resizeTimer: ReturnType<typeof setTimeout> | null = null
let parkTimer: ReturnType<typeof setTimeout> | null = null
let parked = false
let lastFrame = 0
let lastTimePush = 0

function loop(now: number) {
  const dt = lastFrame ? Math.min(64, now - lastFrame) : 16
  lastFrame = now
  // 偏差衰减必须每帧推进，否则真实进度永远追不上外推
  clock.tick(dt)
  // 歌词/进度只需要 60Hz 的视觉刷新：高刷屏（120/240Hz）上每帧都写 runtime.time
  // 会让歌词组件跟着每帧重渲染，白占 CPU 还挤占过渡动画；词板隐藏（parked）时
  // 连这都不用，降到 10Hz 够任务栏歌词换句。
  const step = parked ? 100 : 16
  if (now - lastTimePush >= step) {
    lastTimePush = now
    runtime.time = clock.read()
  }
  raf = requestAnimationFrame(loop)
}

/**
 * 无播放时关闭词板。
 *
 * 判据是「有没有在播的曲目」，不是「有没有歌词」：一首歌没有歌词时信息栏和
 * 媒体控件仍然要能用，把它一起收起来等于把控件锁死在看不见的地方（用户反馈的 bug）。
 * 换歌的瞬间曲名会短暂变化，所以藏之前等 900ms，避免每切一首歌闪一下。
 */
function parkWant(): boolean {
  // 游戏模式里被标记"关闭词板"的程序在前台时，立刻收起，不等那 900ms
  const byGame = runtime.gameOn && runtime.gameHide
  // 总开关关掉 = 词板整个不在；这一条优先于其它条件
  const off = !settings.board.on
  return off || byGame || (settings.behavior.hideWhenIdle && !runtime.trackTitle)
}

function syncPark(): void {
  const want = parkWant()
  const immediate = want && ((runtime.gameOn && runtime.gameHide) || !settings.board.on)
  if (parkTimer) {
    clearTimeout(parkTimer)
    parkTimer = null
  }
  if (want === parked) return
  parkTimer = setTimeout(
    () => {
      parkTimer = null
      if (!isTauri) return
      // 延迟藏板期间曲目可能已经报上来了：按落地这一刻的实时状态再判一次，
      // 不能拿排队时捕获的 want —— 启动时先排了「无曲目→藏」，900ms 内换曲事件来了
      // 又把状态改回「不藏」，排队的那次照样把词板藏掉（表现：开机词板闪一下就不见了）
      const now = parkWant()
      if (now === parked) return
      parked = now
      void setBoardParked(now)
    },
    want && !immediate ? 900 : 0,
  )
}

/**
 * 游戏模式里的锁定：命中且开了「自动锁定」就强制锁上；
 * 离开游戏（或关掉这个开关）时回到用户原本的设置。
 *
 * 注意别把强制锁定写回 `settings.behavior.locked` —— 那会把用户的偏好改掉，
 * 下次退出游戏就变成"一直锁着"。lock-changed 回调里也加了同样的判断。
 */
async function syncGameLock(): Promise<void> {
  if (!isTauri) return
  const want = runtime.gameOn && gameOpt('autoLock') ? true : settings.behavior.locked
  if (runtime.locked !== want) await setLocked(want, true)
}

/** 标记列表推给 Rust，它负责盯前台窗口 */
function pushGameMarked(): void {
  if (!isTauri) return
  void gameSetMarked(
    settings.game.marked.map((g) => g.path),
    settings.game.marked.filter((g) => g.hide).map((g) => g.path),
  )
}

/** 设置页改完尺寸/玻璃色 -> 由词板窗口统一落地，避免两个窗口抢着 resize */
function scheduleResize() {
  if (!isTauri) return
  if (resizeTimer) clearTimeout(resizeTimer)
  if (parkTimer) clearTimeout(parkTimer)
  resizeTimer = setTimeout(() => void applyBoard(settings), 40)
}

let ncmTimer: ReturnType<typeof setTimeout> | null = null

/**
 * 网易云增强：把安装/启用状态推给 Rust（桥接服务/接管判定用）。
 *
 * 启动时还负责「下次启动检查」：设置里记着已安装，但插件文件被用户手动删了，
 * 就清掉本模块自己的设置并解除接管（运行期间不监听文件变化）。
 */
async function pushNcm(): Promise<void> {
  if (!isTauri) return
  const n = settings.lyric.ncmEnhance
  const r = await ncmConfigure(n)
  if (!r) return
  if (n.installed && !r.file_exists) {
    settings.lyric.ncmEnhance = {
      enabled: false,
      installed: false,
      pluginDir: '',
      pluginPath: '',
      pluginVersion: '',
      ncmVersion: '',
      bnVersion: '',
    }
    saveSettings()
    await ncmConfigure(settings.lyric.ncmEnhance)
    void logLine('INFO', '网易云增强：插件文件不存在（可能被手动删除），已清理模块设置')
  }
}

function scheduleNcm(): void {
  if (!isTauri) return
  if (ncmTimer) clearTimeout(ncmTimer)
  ncmTimer = setTimeout(() => void pushNcm(), 120)
}

watch(
  () => settings.lyric.offsetMs,
  () => reapplyOffset(),
)

watch(
  () => [settings.window.width, settings.window.height, settings.glass.tint, settings.glass.alpha],
  scheduleResize,
)

watch(
  () => [settings.behavior.hideWhenIdle, runtime.trackTitle, runtime.gameOn, runtime.gameHide, settings.board.on],
  syncPark,
)
watch(
  [() => runtime.gameOn, () => settings.game.autoLock, () => runtime.gamePath],
  () => void syncGameLock(),
)
watch(() => settings.game.marked, pushGameMarked, { deep: true })

// 播放来源：词板窗口也推一次，保证「只开词板、不打开设置」时偏好同样生效
watch(
  () => settings.lyric.player,
  (v) => void setPlayerPref(v),
)
watch(
  () => settings.lyric.pinPlayer,
  (v) => void setPlayerPin(v),
)
watch(
  () => settings.lyric.audioProbe,
  (v) => void setAudioProbe(v),
)
watch(
  () => settings.lyric.titleClean,
  (v) => void setTitleClean(v),
)

onMounted(async () => {
  raf = requestAnimationFrame(loop)
  // 渲染帧率诊断（正式版常驻）：游戏里掉帧类问题只能靠它从日志分清是
  // 渲染被降频/停摆还是合成层掉帧；正常时 1 分钟一行，异常才多记
  stopFrameDiag = startFrameDiag()
  // 先把磁盘上的设置接上（首次运行会顺手落一份），再拿尺寸去开窗口
  await initSettingsFile()
  // 设置摘要进日志：复盘"某个设置下才出问题"时最省事的一条线索
  void logLine(
    'INFO',
    `设置：${settings.window.width}x${settings.window.height} 字号${settings.appearance.fontSize} ` +
      `行距${settings.appearance.lineHeight} 对齐${settings.appearance.align} ` +
      `旋转${settings.view.rotate ? '开' : '关'} 翻译${settings.view.translation ? '开' : '关'} ` +
      `逐字${settings.view.karaoke ? '开' : '关'} 信息${settings.info.show ? '开' : '关'} ` +
      `锁定${settings.behavior.locked ? '开' : '关'} 关闭词板${settings.behavior.hideWhenIdle ? '开' : '关'} ` +
      `来源${settings.lyric.player || '自动'}${settings.lyric.pinPlayer ? '(锁定)' : ''}`,
  )
  const stopPlayer = await initPlayer()
  offNative = stopPlayer

  if (isTauri) {
    const off = await listenNative({
      onReveal: (v) => {
        runtime.revealed = v
      },
      onPauseHover: (v) => {
        runtime.pauseHover = v
      },
      onLocked: (e) => {
        runtime.locked = e.locked
        if (e.locked) runtime.revealed = false
        // 游戏模式带出来的强制锁定不是用户的偏好，别写回设置，
        // 否则退出游戏后词板就一直锁着了（也是"每次重启都要重新锁一次"的老来源）
        if (e.forced) return
        if (settings.behavior.locked !== e.locked) {
          settings.behavior.locked = e.locked
          saveSettings()
        }
      },
      onGameMode: (g) => {
        runtime.gameOn = g.on
        runtime.gameName = g.name
        runtime.gamePath = g.path
        runtime.gameHide = g.hide
      },
      onViz: (f) => {
        // 写普通对象，不经过 reactive（30fps 会拖垮整棵组件树）
        vizData.frame = f
        vizData.level = f.lv / 255
      },
      onTrayToggle: (what) => {
        // 托盘菜单只发意图，取反和落盘在这里做，跟设置页里的开关同一条路
        if (what === 'board') {
          settings.board.on = !settings.board.on
          saveSettings()
          void applyBoardOn(settings.board.on)
        } else if (what === 'tray') {
          settings.tray.on = !settings.tray.on
          saveSettings()
          void applyTrayOn(settings.tray.on)
        }
      },
    })
    offNative = () => {
      stopPlayer()
      off()
    }

    pushGameMarked()
    await setPlayerPref(settings.lyric.player)
    await setPlayerPin(settings.lyric.pinPlayer)
    await setAudioProbe(settings.lyric.audioProbe)
    await setTitleClean(settings.lyric.titleClean)
    await pushNcm()
    watch(() => settings.lyric.ncmEnhance, scheduleNcm, { deep: true })
    await applyBoard(settings)
    await setAlwaysOnTop(settings.behavior.alwaysOnTop)
    // 启动时按设置显式对齐一次（true/false 都要下发）：
    // 只处理 true 的话，一旦上次是"异常退出 + Rust 默认值"，词板和图标就对不上
    await setLocked(settings.behavior.locked, true)
    await restorePosition()
    // 启动时先按「无播放时关闭词板」的现有判定决定一开始显不显示：
    // 判定为隐藏（没开播放器/没有曲目、或总开关关着）就直接保持停放，
    // 不再先弹出来等 900ms 再消失。之后有曲目时由下面的 watch(syncPark) 放出来。
    if (parkWant()) {
      parked = true
      if (isTauri) await setBoardParked(true)
    } else {
      await showSelf()
    }
    // 面板与任务栏都关着：词板页面不需要跑，挂起 WebView 释放内存（之后由托盘/设置唤醒）
    if (isTauri && !settings.board.on && !settings.tray.on) {
      void boardSetSuspend(true)
    }
    syncPark()

    // 跨窗口同步：storage 事件即时，轮询兜住极端情况
    window.addEventListener('storage', pullSettings)
    poll = setInterval(pullSettings, 900)

    // 可视化配置：任一相关设置变了就下发给 Rust（防抖 200ms）
    watch(
      () => [settings.viz, runtime.gamePath, runtime.trackTitle, settings.board.on],
      () => pushViz(),
      { deep: true },
    )
    pushViz()
    watch(
      () => [settings.tray, runtime.trackTitle],
      () => pushTray(),
      { deep: true },
    )
    pushTray()
    // 任务栏那一行字：换句 / 换色 / 换内容时推一次
    watch([trayShown, trayKey, trayColor, traySecond, trayTitle, trayArtist], () => pushTrayLine())
    pushTrayLine()
    // 封面 + 播放状态（媒体控件那个按钮要画对）
    watch(
      () => [settings.tray.cover, runtime.trackCover],
      () => void pushTrayCover(),
      { immediate: true },
    )
    watch(
      () => runtime.playing,
      (v) => void trayPlaying(v),
      { immediate: true },
    )

    // 右键菜单里的开关文案跟着设置走
    watch(
      () => [settings.board.on, settings.tray.on],
      () => void trayMenuState(settings.board.on, settings.tray.on),
      { immediate: true },
    )
  } else {
    runtime.revealed = true
  }

  window.addEventListener('keydown', onKey)
})

function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape') runtime.menuOpen = false
}

onBeforeUnmount(() => {
  cancelAnimationFrame(raf)
  stopFrameDiag?.()
  offNative?.()
  if (poll) clearInterval(poll)
  if (vizTimer) clearTimeout(vizTimer)
  if (trayTimer) clearTimeout(trayTimer)
  if (resizeTimer) clearTimeout(resizeTimer)
  if (ncmTimer) clearTimeout(ncmTimer)
  window.removeEventListener('storage', pullSettings)
  window.removeEventListener('keydown', onKey)
  // 退出时**不要**再 saveSettings()。
  //
  // 词板窗口被遮挡时 WebView2 会挂起它的定时器，它内存里那份设置可能比设置页
  // 落后好几秒（用户在设置页关掉了歌词面板，这边还是"开"）。临走前整份写回，
  // 等于把用户刚改的设置抹掉 —— 表现就是"关了开关重启又回来了"。
  // 每个改设置的地方（设置页的 90ms 防抖、锁定事件）自己都会落盘，这里不需要补。
})
</script>

<template>
  <Board />
</template>
