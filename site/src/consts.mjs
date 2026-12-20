export const DOCS_URL = 'https://docs.whatomato.habibium.com'
// The app's host, which also serves the home page and the pages about Whatomato (marketing/)
export const APP_URL = 'https://whatomato.habibium.com'
// Where every "Open app" goes: sign-in sends a browser that is already signed in on to the app
export const OPEN_APP_URL = `${APP_URL}/signin`
export const SOURCE_URL = 'https://github.com/habibium/whatomato'
// The docs' first page, where the docs' title, every "Docs" link and the docs' own `/` go
export const DOCS_PATH = '/start/what-it-is/'

/** A docs page's address, for a link from the pages on the app's host */
export const docsUrl = (/** @type {string} */ path) => new URL(path, DOCS_URL).href
