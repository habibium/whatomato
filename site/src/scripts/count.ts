const WEBSITES: Record<string, string> = {
  'whatomato.habibium.com': '9c3917a8-a419-41ce-b436-0158e90db2ff',
  'docs.whatomato.habibium.com': 'bd1684e7-3d10-4331-8e4e-d0b497a0541e',
}

// Counts the page view with a self-hosted Umami, without cookies. The hosts keep previews and other
// people's builds out of the count; the app itself never loads this.
const website = WEBSITES[location.hostname]
if (website && !navigator.webdriver) {
  const payload = {
    website,
    hostname: location.hostname,
    url: location.pathname + location.search,
    title: document.title,
    referrer: document.referrer,
    screen: `${screen.width}x${screen.height}`,
    language: navigator.language,
  }
  navigator.sendBeacon('https://stats.habibium.com/api/send', JSON.stringify({ type: 'event', payload }))
}
