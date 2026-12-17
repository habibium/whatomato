// The build's count goes stale between deploys, so the page asks GitHub too, at most hourly
const KEY = 'whatomato-docs:stars'
const HOUR = 60 * 60 * 1000
const repo = document.querySelector<HTMLElement>('[data-repo]')?.dataset.repo

function show(count: number) {
  const text = new Intl.NumberFormat('en', { notation: 'compact' }).format(count)
  for (const element of document.querySelectorAll<HTMLElement>('[data-stars]')) {
    element.textContent = text
    element.parentElement?.removeAttribute('hidden')
  }
}

let cached: { count: number; at: number } | null = null
try {
  cached = JSON.parse(localStorage.getItem(KEY) ?? 'null')
} catch {}

if (cached && typeof cached.count === 'number' && Date.now() - cached.at < HOUR) {
  show(cached.count)
} else if (repo) {
  fetch(`https://api.github.com/repos/${repo}`)
    .then((response) => (response.ok ? response.json() : null))
    .then((data) => {
      if (typeof data?.stargazers_count !== 'number') return
      show(data.stargazers_count)
      try {
        localStorage.setItem(KEY, JSON.stringify({ count: data.stargazers_count, at: Date.now() }))
      } catch {}
    })
    .catch(() => {})
}
