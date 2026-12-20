import { gsap } from 'gsap'
import { ScrollTrigger } from 'gsap/ScrollTrigger'

gsap.registerPlugin(ScrollTrigger)

const root = document.documentElement
const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches

// The hero arrives once: the headline word by word, then its line and button, while the app window
// settles into its frame and the card lands on it. Past the 700ms mark the CSS has already shown it.
function enter() {
  const hero = document.querySelector<HTMLElement>('[data-enter]')
  if (!hero || reduced || root.classList.contains('m-entered')) return
  const words = hero.querySelectorAll('h1 .w > span')
  const after = hero.querySelectorAll('.hero__lead, .hero__c .btn')
  const shot = hero.querySelector('.hero__window')
  const card = hero.querySelector('.hero__card')

  // The start state is set before the CSS one is dropped, so nothing flashes in between; y is zeroed
  // because GSAP would otherwise keep the CSS pre-state's translate as y under the yPercent
  gsap.set(words, { y: 0, yPercent: 108 })
  gsap.set(after, { autoAlpha: 0, y: 12 })
  if (shot) gsap.set(shot, { y: 28, scale: 0.98 })
  if (card) gsap.set(card, { y: 36 })
  root.classList.add('m-js')

  const moved = [...words, ...after, shot, card].filter((el): el is Element => el !== null)
  const timeline = gsap.timeline({
    defaults: { ease: 'expo.out' },
    onComplete: () => {
      gsap.set(moved, { clearProps: 'transform,opacity,visibility' })
      root.classList.add('m-entered')
    },
  })
  timeline
    .to(words, { yPercent: 0, duration: 0.7, stagger: 0.045 }, 0)
    .to(after, { autoAlpha: 1, y: 0, duration: 0.52, stagger: 0.06, ease: 'power3.out' }, 0.32)
  if (shot) timeline.to(shot, { y: 0, scale: 1, duration: 1 }, 0.08)
  if (card) timeline.to(card, { y: 0, duration: 0.85 }, 0.3)
}

// Each page's scene is its own module, at the path the moment's name gives, handed the bundled GSAP
function mountMoments() {
  for (const host of document.querySelectorAll<HTMLElement>('[data-moment]')) {
    const id = host.dataset.moment
    if (!id || !/^[a-z-]+$/.test(id)) continue
    import(/* @vite-ignore */ `/moments/${id}/moment.js`)
      .then((module: { default: (host: HTMLElement, lib: { gsap: typeof gsap; ScrollTrigger: typeof ScrollTrigger }) => void }) => {
        module.default(host, { gsap, ScrollTrigger })
        host.setAttribute('data-moment-mounted', '')
      })
      .catch((error: unknown) => {
        host.setAttribute('data-moment-failed', String(error).slice(0, 120))
      })
  }
}

enter()
mountMoments()
// Web fonts change the headings' heights, which the scenes measure
document.fonts.ready.then(() => ScrollTrigger.refresh())
