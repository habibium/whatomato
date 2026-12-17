// The statement ripples like type under water where the pointer crosses it, and settles back within about a second
const fine = matchMedia('(hover: hover) and (pointer: fine)').matches
const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches

for (const section of document.querySelectorAll('[data-moment="liquid-type"]')) {
  section.setAttribute('data-moment-mounted', '')
  const heading = section.querySelector('[data-statement-text]')
  const filter = section.querySelector('filter')
  const map = filter?.querySelector('feDisplacementMap')
  if (!heading || !map || !fine || reduced) continue

  let strength = 0
  let frame = 0
  const settle = () => {
    strength *= 0.86
    if (strength < 0.4) {
      strength = 0
      heading.style.filter = ''
      frame = 0
      return
    }
    map.setAttribute('scale', strength.toFixed(1))
    frame = requestAnimationFrame(settle)
  }

  // The filter is applied only while the type moves
  heading.addEventListener('pointermove', (event) => {
    strength = Math.min(strength + Math.hypot(event.movementX, event.movementY) * 0.6, 26)
    heading.style.filter = `url(#${filter.id})`
    if (!frame) frame = requestAnimationFrame(settle)
  })
}
