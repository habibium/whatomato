import { readFileSync } from 'node:fs'

// openapi.json carries the Cargo workspace version, as it does for the web app
export const appVersion = JSON.parse(
  readFileSync(new URL('../../openapi.json', import.meta.url), 'utf8'),
).info.version
