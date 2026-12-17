// The section holds on screen for two screens of scroll while its steps take turns, the frame showing each one's picture
const wide = matchMedia('(min-width: 1024px) and (min-height: 700px)')
const reduced = matchMedia('(prefers-reduced-motion: reduce)')

for (const section of document.querySelectorAll('[data-moment="pinned-chapters"]')) {
  const steps = [...section.querySelectorAll('[data-step]')]
  const pics = [...section.querySelectorAll('[data-pic]')]
  let current = -1

  const show = (index) => {
    if (index === current) return
    current = index
    steps.forEach((step, i) => step.toggleAttribute('data-on', i === index))
    pics.forEach((pic, i) => pic.toggleAttribute('data-on', i === index))
  }

  const update = () => {
    const rect = section.getBoundingClientRect()
    const run = rect.height - innerHeight
    const progress = run > 0 ? Math.min(Math.max(-rect.top / run, 0), 0.999) : 0
    show(Math.floor(progress * steps.length))
  }

  const start = () => {
    if (!wide.matches || reduced.matches) {
      section.removeAttribute('data-running')
      removeEventListener('scroll', update)
      return
    }
    section.setAttribute('data-running', '')
    addEventListener('scroll', update, { passive: true })
    update()
  }

  section.setAttribute('data-moment-mounted', '')
  start()
  wide.addEventListener('change', start)
}
