interface Env {
  ASSETS: { fetch(request: Request): Promise<Response> }
}

// The app's session cookie over https (server/src/auth/cookie.rs). Holding one is enough: the app
// sends a browser whose session has ended on to sign-in.
const SESSION = /(?:^|;\s*)__Host-session=/

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url)
    // A signed-in browser has no use for the home page and goes to the app's, as `/` does in the app
    if (pathname === '/' && SESSION.test(request.headers.get('Cookie') ?? '')) {
      return Response.redirect(new URL('/messages', request.url).href, 302)
    }
    return env.ASSETS.fetch(request)
  },
}
