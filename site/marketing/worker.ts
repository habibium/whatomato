interface Env {
  ASSETS: { fetch(request: Request): Promise<Response> }
}

// The app's session cookie over https (server/src/auth/cookie.rs). Holding one is enough: the app
// sends a browser whose session has ended on to sign-in.
const SESSION = /(?:^|;\s*)__Host-session=/

// Sec-Fetch-Site for a link on these pages, in the app or in the docs. A browser that opens the
// address itself sends `none`, and one following another site's link `cross-site`.
const OUR_LINKS = new Set(['same-origin', 'same-site'])

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url)
    // A signed-in browser goes on to the app's home, as `/` does in the app, unless one of our links
    // brought it here for the home page
    if (
      pathname === '/' &&
      SESSION.test(request.headers.get('Cookie') ?? '') &&
      !OUR_LINKS.has(request.headers.get('Sec-Fetch-Site') ?? '')
    ) {
      return Response.redirect(new URL('/messages', request.url).href, 302)
    }
    return env.ASSETS.fetch(request)
  },
}
