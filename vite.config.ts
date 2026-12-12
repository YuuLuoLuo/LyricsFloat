import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: '127.0.0.1',
    watch: {
      // src-tauri/target 是 cargo 的产物目录，一次 release 构建会往里写几万个文件。
      // 不排除的话 dev 服务器会不停触发整页刷新（页面正在跑动画时尤其像"卡死"）。
      ignored: ['**/src-tauri/**', '**/dist/**'],
    },
  },
  build: {
    target: 'chrome110',
    sourcemap: false,
  },
})
