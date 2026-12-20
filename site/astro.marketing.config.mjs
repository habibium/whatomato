// @ts-check
import sitemap from '@astrojs/sitemap'
import { defineConfig } from 'astro/config'

import { appVersion } from './integrations/app-version.mjs'
import { APP_URL } from './src/consts.mjs'

// The home page and the pages about Whatomato, served on the app's host by wrangler.marketing.jsonc.
// The docs are astro.config.mjs.
export default defineConfig({
  site: APP_URL,
  srcDir: './marketing',
  publicDir: './marketing/public',
  outDir: './dist-marketing',
  // Kept apart from the docs' cache, so neither build discards the other's
  cacheDir: './node_modules/.astro-marketing',
  trailingSlash: 'always',
  server: { port: 4322 },
  vite: {
    define: { __APP_VERSION__: JSON.stringify(appVersion) },
  },
  integrations: [sitemap()],
})
