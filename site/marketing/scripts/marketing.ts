type Theme = 'auto' | 'dark' | 'light'

// The app's key and values (web/src/lib/theme.ts), as these pages share its host: one choice holds in both
const THEME_KEY = 'wa-color-scheme'
const root = document.documentElement

const parseTheme = (value: unknown): Theme =>
  value === 'dark' || value === 'light' || value === 'auto' ? value : 'auto'

function loadTheme(): Theme {
  try {
    return parseTheme(localStorage.getItem(THEME_KEY))
  } catch {
    return 'auto'
  }
}

function applyTheme(theme: Theme) {
  const scheme =
    theme === 'auto' ? (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark') : theme
  root.dataset.theme = scheme
  // Each screenshot's dark source follows the theme on screen, so only that scheme's file is fetched
  const media = theme === 'auto' ? '(prefers-color-scheme: dark)' : theme === 'dark' ? 'all' : 'not all'
  for (const source of document.querySelectorAll<HTMLSourceElement>('source[data-scheme="dark"]')) {
    if (source.media !== media) source.media = media
  }
  for (const select of document.querySelectorAll<HTMLSelectElement>('[data-theme-select]')) {
    select.value = theme
  }
  try {
    localStorage.setItem(THEME_KEY, theme === 'auto' ? 'system' : theme)
  } catch {}
}

applyTheme(loadTheme())
for (const select of document.querySelectorAll<HTMLSelectElement>('[data-theme-select]')) {
  select.addEventListener('change', () => applyTheme(parseTheme(select.value)))
}
matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => {
  if (loadTheme() === 'auto') applyTheme('auto')
})

const mega = document.querySelector<HTMLElement>('[data-mega]')
const megaButton = document.querySelector<HTMLButtonElement>('.nav__more')
const megaWord = document.querySelector<HTMLElement>('[data-mega-word]')
let openTimer = 0
let closeTimer = 0

function setMega(open: boolean) {
  if (!mega || !megaButton) return
  mega.toggleAttribute('data-open', open)
  megaButton.setAttribute('aria-expanded', String(open))
}

if (mega && megaButton && megaWord) {
  megaButton.addEventListener('click', () => setMega(!mega.hasAttribute('data-open')))
  const fine = matchMedia('(hover: hover) and (pointer: fine)')
  for (const element of [megaWord, megaButton, mega]) {
    element.addEventListener('pointerenter', () => {
      if (!fine.matches) return
      clearTimeout(closeTimer)
      // A pointer passing over the word on its way elsewhere opens nothing
      openTimer = window.setTimeout(() => setMega(true), 150)
    })
    element.addEventListener('pointerleave', () => {
      clearTimeout(openTimer)
      closeTimer = window.setTimeout(() => setMega(false), 120)
    })
  }
  mega.addEventListener('focusout', (event) => {
    if (!mega.contains(event.relatedTarget as Node | null)) setMega(false)
  })
}

const sheet = document.querySelector<HTMLElement>('[data-sheet]')
const toggle = document.querySelector<HTMLButtonElement>('.nav__toggle')

function setSheet(open: boolean) {
  if (!sheet || !toggle) return
  sheet.toggleAttribute('data-open', open)
  toggle.setAttribute('aria-expanded', String(open))
  toggle.setAttribute('aria-label', open ? 'Close the menu' : 'Menu')
}

toggle?.addEventListener('click', () => setSheet(!sheet?.hasAttribute('data-open')))
sheet?.addEventListener('click', (event) => {
  if ((event.target as Element).closest('a')) setSheet(false)
})

document.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape') return
  if (mega?.hasAttribute('data-open')) {
    setMega(false)
    megaButton?.focus()
  }
  if (sheet?.hasAttribute('data-open')) {
    setSheet(false)
    toggle?.focus()
  }
})
