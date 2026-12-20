# Whatomato documentation

The public site, built with [Astro](https://astro.build), in two builds on two hosts:

- the documentation, with [Starlight](https://starlight.astro.build), at https://docs.whatomato.habibium.com;
- the marketing pages, a home page and three pages about what Whatomato does, on the app's own host, https://whatomato.habibium.com.

Both are static and deploy by themselves, apart from the app image, so fixing a page never restarts anyone's WhatsApp connection.

## Commands

Run these from the repository root.

| Command | What it does |
| --- | --- |
| `pnpm --dir site install` | Install the dependencies, once |
| `just docs` | Serve the docs at http://localhost:4321, reloading as pages change |
| `just marketing` | Serve the marketing pages at http://localhost:4322 |
| `just check-site` | What CI runs: type-check, then build the docs, which fails on a broken internal link, and the marketing pages |
| `pnpm --dir site preview` | Serve the last build |

## Layout

| Path | What it holds |
| --- | --- |
| `src/content/docs/` | The docs, as Markdown. The folder is the URL |
| `marketing/pages/` | The marketing pages, at `/`, `/ai-agents/`, `/security/` and `/self-hosting/` on the app's host |
| `marketing/layouts/Marketing.astro` | Their header, the docs panel and the footer |
| `marketing/styles/marketing.css` | Their styles: the docs' wash, sheet and ink, the tomato's green, Gabarito headings |
| `marketing/components/` | Their pieces: `Pic` shows a screenshot pair as one picture, `Words` splits a heading into words that rise, and `Scene` holds a page's scroll scene |
| `marketing/scripts/motion.ts` | Their motion: the hero's entrance, and the loader that hands each scene GSAP |
| `marketing/public/moments/` | The scripts that run each scene, one folder each |
| `marketing/worker.ts` | Sends a signed-in browser from `/` on to the app, unless a link on these pages, in the app or in the docs brought it |
| `astro.config.mjs` | The docs' settings and the sidebar, listed by hand |
| `astro.marketing.config.mjs` | The marketing pages' settings: their source in `marketing/`, their build in `dist-marketing/` |
| `src/consts.mjs` | The docs' address, the app's address, where **Open app** goes, the source address and the docs' first page |
| `src/stars.mjs` | Fetches the repository's star count for the header, once per build |
| `src/styles/theme.css` | The app's colours, type and framed sheet, carried over to Starlight |
| `src/components/` | The Starlight components replaced to match the app, and `Screenshot`. `SiteTitle` links the name to the home page and **Docs** to the docs' first page; `Header` centres the search box; `SocialIcons` holds the star count and **Open app**, in the header and the phone menu |
| `src/assets/screenshots/` | The pictures of the app, each as a light and a dark file |
| `screenshots/` | The demo the pictures are taken from, and the scripts that take them |
| `integrations/changelog.mjs` | Writes the Changelog page from the repository's `CHANGELOG.md` |
| `public/_headers`, `marketing/public/_headers` | Cache and security headers Cloudflare applies |
| `public/_redirects` | Sends the docs' `/` to their first page |
| `marketing/public/og.jpg` | The marketing pages' share picture |
| `public/install.sh` | Installer for the `whatomato` command, served at `/install.sh` |
| `wrangler.jsonc` | Where and how the docs deploy |
| `wrangler.marketing.jsonc` | Where and how the marketing pages deploy: the routes they take on the app's host |

## Writing a page

1. Add a Markdown file under `src/content/docs/`, with a `title` and a `description`. The description is shown under the title as the page's opening line.
2. Add its slug to the sidebar in `astro.config.mjs`.
3. Link to other pages with absolute paths that end in a slash, such as `/guides/templates/`.

Use `.mdx` only when a page needs a component, such as `Steps`, `Tabs` or `Screenshot`. In MDX a bare `{` starts an expression, so keep `{{variables}}` inside code.

A picture of the app goes in with `<Screenshot name="messages-list" alt="..." />`, after `import Screenshot from '../../../components/Screenshot.astro'`. It shows the light or the dark file to match the reader's theme. [screenshots/README.md](screenshots/README.md) says how the pictures are taken, and from what.

## The marketing pages

`/` is the home page, and `/ai-agents/`, `/security/` and `/self-hosting/` say what Whatomato does for each subject, linking into the docs for the details. They are their own Astro build in `marketing/`, served on the app's host, so the docs' host holds only the docs. They keep the app's theme choice, under its `wa-color-scheme` key.

- Their links into the docs cross hosts, so each is a full address from `docsUrl()` in `src/consts.mjs`. No build checks those, so open a new one once.
- On the app's host the app answers every path these pages don't. A browser signed in to the app that opens `/` itself, or from another site's link, goes straight to the app; a link on these pages, the app's **Website** or the docs' title shows it the home page, which the worker tells apart by `Sec-Fetch-Site`. The app sends `/?…` to `/`, since a Cloudflare route can't match a query string.

- Every claim on them comes from the docs or the code. Show UI labels in bold as the app shows them, and keep the copy plain: no prices, customer counts, quotes or figures the code doesn't set.
- Keep them short, so each reads in under 30 seconds: a heading of six words at most, then one sentence or three short rows. Detail goes in the docs, with a link.
- Each section is one or two screens tall at desktop width and shows a picture of the app from the demo, or the commands it describes, as `<Pic name="..." alt="..." width={...} />` inside a `.shot`. The new shots in [screenshots/README.md](screenshots/README.md) are the ones these pages use.
- The hero enters once on load, and section headings rise word by word as they come up the screen, on a CSS scroll timeline. Each page has one scroll scene, whose element carries `data-moment` with its name; its script is `marketing/public/moments/<name>/moment.js`, which `marketing/scripts/motion.ts` loads with GSAP. GSAP loads on these pages only, never on the docs.
- Everything stands still under reduced motion and reads whole without JavaScript. Below 1024px wide a scene is a list of steps, each with its picture.
- A new page passes `title`, `description` and its closing heading to the layout, and gets a link in the layout's `pages` list and a route in `wrangler.marketing.jsonc`; without the route the app answers its address.

The docs' title links **Whatomato** to the home page on the app's host and **Docs** to `DOCS_PATH` in `src/consts.mjs`.

The header's star count is fetched when the site builds, with `GITHUB_TOKEN` if it is set, and each page asks GitHub again at most once an hour. A build that can't reach GitHub shows the button without a count.

The docs also publish themselves for language models at `/llms.txt`, `/llms-full.txt` and `/llms-small.txt`.

## Deploying

Cloudflare serves the docs at https://docs.whatomato.habibium.com, as static assets of a Worker with no script. The marketing pages are a second Worker, `whatomato-marketing`, whose routes on whatomato.habibium.com take only their own paths, so every other path still reaches the app; its script runs for `/` alone. `.github/workflows/docs.yml` does the rest:

| When | What happens |
| --- | --- |
| A pull request, or a push to `main`, that touches the site, `CHANGELOG.md` or `openapi.json` | Type-checks and builds both, which fails on a broken docs link. Nothing is published. |
| A stable release tag, `vX.Y.Z` | Builds both from the tag and deploys them, the marketing pages first, with that version and its changelog. Pre-releases don't deploy. |
| A run by hand from the **Actions** tab | Builds and deploys the branch or tag you pick: `main` to publish a docs fix before the next release, a tag to publish that release again. |

So the live docs always describe the latest stable release. `just release` pushes the tag, and the docs follow without another step.

Deploys run in the GitHub environment `docs`, which only `main` and `v*` tags may use and which holds two secrets: `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN`. A deploy without them fails and says so. To make the token, create one in Cloudflare from the **Edit Cloudflare Workers** template, limited to the account and to the `habibium.com` zone, then run `gh secret set CLOUDFLARE_API_TOKEN --env docs` and paste it.

The first deploy creates the docs' Worker, the DNS record for the host in `wrangler.jsonc` and its certificate. The marketing Worker's routes need no record of their own: the app's host is already proxied by Cloudflare, and the same token may edit routes in the zone.

To serve the docs from another address, change `DOCS_URL` in `src/consts.mjs`, the route in `wrangler.jsonc`, the environment's `url` in the workflow and `DOCS_URL` in `web/src/lib/source.ts` together. The app's host is `APP_URL` in `src/consts.mjs`, the routes in `wrangler.marketing.jsonc` and `WEBSITE_URL` in `web/src/lib/source.ts`.

To deploy from your own machine instead: `pnpm --dir site run deploy` and `pnpm --dir site run deploy:marketing`, after `pnpm --dir site exec wrangler login`.
