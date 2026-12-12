import { createApp } from 'vue'
import './styles/theme.css'
import { currentLabel } from './core/bridge'

async function boot() {
  // 浏览器预览时没有 Tauri 的窗口标签，允许用 ?w=tray 手动指定
  const fallback = new URLSearchParams(location.search).get('w') || ''
  // 任务栏窗口用 URL 标记识别（浏览器预览时没有 Tauri 标签，Tauri 里也一致）
  // 任务栏歌词现在是原生 Direct2D 窗口（src-tauri/src/tray_native.rs），
  // 不再有 webview，所以这里没有 tray 分支了。
  const label = fallback || (await currentLabel())

  if (label === 'settings') {
    document.title = 'LyricsFloat 设置'
    document.body.classList.add('win-settings')
    const { default: SettingsApp } = await import('./views/SettingsApp.vue')
    createApp(SettingsApp).mount('#app')
  } else {
    document.body.classList.add('win-board')
    const { default: BoardApp } = await import('./App.vue')
    createApp(BoardApp).mount('#app')
  }
}

void boot()
