import { defineConfig } from 'vite'
import { svelte, vitePreprocess } from '@sveltejs/vite-plugin-svelte'

export default defineConfig({
  base: './',
  server: { port: 5174, strictPort: true },
  plugins: [svelte({ preprocess: vitePreprocess(), compilerOptions: { runes: true } })]
})
