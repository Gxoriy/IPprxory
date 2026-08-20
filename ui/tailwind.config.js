/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{ts,tsx}'],
  darkMode: ['class', '[data-theme="dark"]'],
  theme: {
    extend: {
      colors: {
        // 统一 accent 蓝（参考 ai-control-console.html 设计令牌）
        brand: {
          50: '#eef4ff',
          100: '#dbe7ff',
          200: '#c2d6ff',
          500: '#4f8cff',
          600: '#3b78f0',
          700: '#2f63d6',
        },
        // 语义色（映射到 index.css 的 CSS 变量，支持亮/暗切换）
        panel: 'rgb(var(--panel) / <alpha-value>)',
        'panel-muted': 'rgb(var(--panel-muted) / <alpha-value>)',
        ink: 'rgb(var(--text) / <alpha-value>)',
        'ink-strong': 'rgb(var(--text-strong) / <alpha-value>)',
        muted: 'rgb(var(--muted) / <alpha-value>)',
        line: 'rgb(var(--border) / <alpha-value>)',
        ok: 'rgb(var(--ok) / <alpha-value>)',
        'ok-weak': 'rgb(var(--ok-weak) / <alpha-value>)',
        warn: 'rgb(var(--warn) / <alpha-value>)',
        'warn-weak': 'rgb(var(--warn-weak) / <alpha-value>)',
        danger: 'rgb(var(--danger) / <alpha-value>)',
        'danger-weak': 'rgb(var(--danger-weak) / <alpha-value>)',
        accent: 'rgb(var(--accent) / <alpha-value>)',
        'accent-weak': 'rgb(var(--accent-weak) / <alpha-value>)',
      },
      borderRadius: {
        xl: '12px',
        '2xl': '16px',
      },
      boxShadow: {
        soft: '0 2px 10px rgba(20,30,50,0.06)',
        'soft-dark': '0 2px 14px rgba(0,0,0,0.35)',
      },
    },
  },
  plugins: [],
}
