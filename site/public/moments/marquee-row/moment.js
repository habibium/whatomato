// The row of repeat rules moves sideways; it rests as a wrapped row on a phone and under reduced motion
const still =
  matchMedia('(prefers-reduced-motion: reduce)').matches || matchMedia('(max-width: 639px)').matches

for (const marquee of document.querySelectorAll('[data-moment="marquee-row"]')) {
  marquee.setAttribute('data-moment-mounted', '')
  if (still) continue
  marquee.setAttribute('data-running', '')
  const button = marquee.querySelector('[data-marquee-pause]')
  const label = button?.querySelector('[data-label]')
  button?.addEventListener('click', () => {
    const paused = marquee.toggleAttribute('data-paused')
    button.setAttribute('aria-pressed', String(paused))
    if (label) label.textContent = paused ? 'Play the moving row' : 'Pause the moving row'
  })
}
