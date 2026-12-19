// A scene holds its stage for one screen of scroll while its steps take turns: the frame wipes up from one
// real screen to the next, and the step in hand turns to ink word by word. It runs from 1024px wide on a
// screen 640px tall; elsewhere, under reduced motion and without script, each step stands with its picture.
const LIVE = '(min-width: 1024px) and (min-height: 640px) and (prefers-reduced-motion: no-preference)'

export default function mount(host, { gsap }) {
  const steps = [...host.querySelectorAll('.scene__step')]
  const pics = steps.map((step) => step.querySelector('.scene__pic'))
  const frame = host.querySelector('.scene__frame')
  if (steps.length < 2 || !frame || pics.some((pic) => !pic)) return
  const words = steps.map((step) => [...step.querySelectorAll('.scene__say .w')])
  const shots = pics.map((pic) => pic.querySelector('img, .terminal') ?? pic)
  const hidden = 'inset(100% 0% 0% 0%)'
  const shown = 'inset(0% 0% 0% 0%)'

  gsap.matchMedia().add(LIVE, () => {
    host.classList.add('is-live')
    // The stage fills each of its two screens in turn, which the screen rules can't see in a sticky box
    host.setAttribute('data-screen', 'free')
    // The pictures share one frame while it runs, stacked in step order; each goes home again at rest
    for (const pic of pics) frame.append(pic)
    gsap.set(pics.slice(1), { clipPath: hidden })
    gsap.set([...steps.slice(1), ...words.slice(1).flat()], { '--on': 0 })

    // Scrubbed, so it runs back on the way up; each end holds a whole step
    const timeline = gsap.timeline({
      defaults: { ease: 'power2.inOut' },
      scrollTrigger: { trigger: host, start: 'top top', end: 'bottom bottom', scrub: 0.6 },
    })
    timeline.to({}, { duration: 0.3 })
    for (let i = 1; i < steps.length; i++) {
      const at = timeline.duration()
      timeline
        .to(shots[i - 1], { scale: 0.94, autoAlpha: 0.4, duration: 0.6 }, at)
        .fromTo(pics[i], { clipPath: hidden }, { clipPath: shown, duration: 0.6, ease: 'power3.out' }, at)
        .fromTo(shots[i], { y: 48 }, { y: 0, duration: 0.6, ease: 'power3.out' }, at)
        .to([steps[i - 1], ...words[i - 1]], { '--on': 0, duration: 0.25 }, at)
        .to(steps[i], { '--on': 1, duration: 0.25 }, at)
        .to(words[i], { '--on': 1, duration: 0.18, stagger: 0.07 }, at + 0.06)
        .to({}, { duration: 0.35 })
    }

    return () => {
      pics.forEach((pic, i) => steps[i].append(pic))
      host.classList.remove('is-live')
      host.removeAttribute('data-screen')
    }
  })
}
