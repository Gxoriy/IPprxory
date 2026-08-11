/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{ts,tsx}'],
  theme: {
    extend: {
      colors: {
        brand: {
          50: '#eef6ff',
          100: '#d9eaff',
          500: '#2f7df6',
          600: '#1f63d6',
          700: '#194fa9',
        },
      },
    },
  },
  plugins: [],
}
