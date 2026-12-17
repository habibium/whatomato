// The statement's letters fly into the line as the section rises, whole before it reaches the middle of the screen
const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches

for (const section of document.querySelectorAll('[data-moment="letters-assemble"]')) {
  section.setAttribute('data-moment-mounted', '')
  const heading = section.querySelector('[data-statement-text]')
  if (!heading || reduced) continue

  const text = heading.textContent.trim()
  heading.setAttribute('aria-label', text)
  heading.textContent = ''
  const letters = []
  // Fixed offsets, so every visit scatters the letters the same way
  let seed = 11
  const random = () => ((seed = (seed * 9301 + 49297) % 233280) / 233280) * 2 - 1
  for (const word of text.split(' ')) {
    const group = document.createElement('span')
    group.className = 'word'
    group.setAttribute('aria-hidden', 'true')
    for (const char of word) {
      const letter = document.createElement('span')
      letter.className = 'letter'
      letter.textContent = char
      letter.dataset.dx = String(random() * 120)
      letter.dataset.dy = String(80 + random() * 100)
      letter.dataset.r = String(random() * 36)
      group.append(letter)
      letters.push(letter)
    }
    heading.append(group, ' ')
  }

  const update = () => {
    const rect = section.getBoundingClientRect()
    const progress = Math.min(Math.max((innerHeight - rect.top) / (innerHeight * 0.5), 0), 1)
    letters.forEach((letter, index) => {
      const begin = (index / letters.length) * 0.5
      const t = Math.min(Math.max((progress - begin) / 0.5, 0), 1)
      const left = 1 - t * (2 - t)
      letter.style.transform = left
        ? `translate(${Number(letter.dataset.dx) * left}px, ${Number(letter.dataset.dy) * left}px) rotate(${Number(letter.dataset.r) * left}deg)`
        : ''
      letter.style.opacity = String(0.15 + 0.85 * t)
    })
  }

  addEventListener('scroll', update, { passive: true })
  addEventListener('resize', update)
  update()
}
