import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// 构建产物直接输出到仓库根目录的 web/，由管理面 API（--web ./web）托管。
// base 设为 './' 以保证从任意挂载路径（含反向代理子路径）都能正确加载资源。
export default defineConfig({
  plugins: [react()],
  base: './',
  build: {
    outDir: '../web',
    emptyOutDir: true,
    chunkSizeWarningLimit: 1500,
  },
})
