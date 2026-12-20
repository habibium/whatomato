// The statement turns from half ink to ink word by word as its section rises into the screen, whole by the
// time it reaches the top, and runs back on the way up. It runs on a phone too; under reduced motion and
// without script it stands in ink.
export default function mount(host, { gsap }) {
  const words = [...host.querySelectorAll('.statement__text .w, .statement__lead .w')]
  if (!words.length) return

  gsap.matchMedia().add('(prefers-reduced-motion: no-preference)', () => {
    gsap.set(words, { '--on': 0 })
    gsap.to(words, {
      '--on': 1,
      ease: 'none',
      duration: 0.3,
      stagger: 0.12,
      scrollTrigger: { trigger: host, start: 'top 78%', end: 'top 4%', scrub: true },
    })
  })
}
