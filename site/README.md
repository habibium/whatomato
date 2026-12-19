# Whatomato documentation

The public site, built with [Astro](https://astro.build) and [Starlight](https://starlight.astro.build). It holds a home page, three pages about what Whatomato does, and the documentation. It is a static site that deploys by itself, apart from the app image, so fixing a page never restarts anyone's WhatsApp connection.

## Commands

Run these from the repository root.

| Command | What it does |
| --- | --- |
| `pnpm --dir site install` | Install the dependencies, once |
| `just docs` | Serve the site at http://localhost:4321, reloading as pages change |
| `just check-site` | What CI runs: type-check, then build, which fails on a broken internal link |
| `pnpm --dir site preview` | Serve the last build |

## Layout

| Path | What it holds |
| --- | --- |
| `src/content/docs/` | The docs, as Markdown. The folder is the URL |
| `src/pages/` | The home page and the pages about agents, security and self-hosting, outside Starlight, at `/`, `/ai-agents/`, `/security/` and `/self-hosting/` |
| `src/layouts/Marketing.astro` | Their header, the docs panel and the footer |
| `src/styles/marketing.css` | Their styles: the docs' wash, sheet and ink, the tomato's green, Gabarito headings |
| `src/components/marketing/` | Their pieces: `Pic` shows a screenshot pair as one picture, `Words` splits a heading into words that rise, and `Scene` holds a page's scroll scene |
| `src/scripts/motion.ts` | Their motion: the hero's entrance, and the loader that hands each scene GSAP |
| `public/moments/` | The scripts that run each scene, one folder each |
| `astro.config.mjs` | Site settings and the sidebar, listed by hand |
| `src/consts.mjs` | The site's address, the app's address, the source address and the docs' first page |
| `src/stars.mjs` | Fetches the repository's star count for the header, once per build |
| `src/styles/theme.css` | The app's colours, type and framed sheet, carried over to Starlight |
| `src/components/` | The Starlight components replaced to match the app, and `Screenshot`. `SiteTitle` links the name to the home page and **Docs** to the docs' first page; `Header` centres the search box; `SocialIcons` holds the star count and **Open app**, in the header and the phone menu |
| `src/assets/screenshots/` | The pictures of the app, each as a light and a dark file |
| `screenshots/` | The demo the pictures are taken from, and the scripts that take them |
| `integrations/changelog.mjs` | Writes the Changelog page from the repository's `CHANGELOG.md` |
| `public/_headers` | Cache and security headers Cloudflare applies |
| `public/og.jpg` | The share picture of the pages outside the docs |
| `public/install.sh` | Installer for the `whatomato` command, served at `/install.sh` |
| `wrangler.jsonc` | Where and how the site deploys |

## Writing a page

1. Add a Markdown file under `src/content/docs/`, with a `title` and a `description`. The description is shown under the title as the page's opening line.
2. Add its slug to the sidebar in `astro.config.mjs`.
3. Link to other pages with absolute paths that end in a slash, such as `/guides/templates/`.

Use `.mdx` only when a page needs a component, such as `Steps`, `Tabs` or `Screenshot`. In MDX a bare `{` starts an expression, so keep `{{variables}}` inside code.

A picture of the app goes in with `<Screenshot name="messages-list" alt="..." />`, after `import Screenshot from '../../../components/Screenshot.astro'`. It shows the light or the dark file to match the reader's theme. [screenshots/README.md](screenshots/README.md) says how the pictures are taken, and from what.

## The pages outside the docs

`/` is the home page, and `/ai-agents/`, `/security/` and `/self-hosting/` say what Whatomato does for each subject, linking into the docs for the details. They are Astro pages in `src/pages/` with their own layout, so Starlight's sidebar and search stay with the docs. They keep the docs' theme choice, under the same `starlight-theme` key.

- Every claim on them comes from the docs or the code. Show UI labels in bold as the app shows them, and keep the copy plain: no prices, customer counts, quotes or figures the code doesn't set.
- Keep them short, so each reads in under 30 seconds: a heading of six words at most, then one sentence or three short rows. Detail goes in the docs, with a link.
- Each section is one or two screens tall at desktop width and shows a picture of the app from the demo, or the commands it describes, as `<Pic name="..." alt="..." width={...} />` inside a `.shot`. The new shots in [screenshots/README.md](screenshots/README.md) are the ones these pages use.
- The hero enters once on load, and section headings rise word by word as they come up the screen, on a CSS scroll timeline. Each page has one scroll scene, whose element carries `data-moment` with its name; its script is `public/moments/<name>/moment.js`, which `src/scripts/motion.ts` loads with GSAP. GSAP loads on these pages only, never on the docs.
- Everything stands still under reduced motion and reads whole without JavaScript. Below 1024px wide a scene is a list of steps, each with its picture.
- A new page passes `title`, `description` and its closing heading to the layout, and gets a link in the layout's `pages` list.

The docs' title links **Whatomato** to `/` and **Docs** to `DOCS_PATH` in `src/consts.mjs`.

The header's star count is fetched when the site builds, with `GITHUB_TOKEN` if it is set, and each page asks GitHub again at most once an hour. A build that can't reach GitHub shows the button without a count.

The site also publishes itself for language models at `/llms.txt`, `/llms-full.txt` and `/llms-small.txt`.

## Deploying

The site is served by Cloudflare at https://docs.whatomato.habibium.com, as static assets of a Worker with no script. `.github/workflows/docs.yml` does the rest:

| When | What happens |
| --- | --- |
| A pull request, or a push to `main`, that touches the site, `CHANGELOG.md` or `openapi.json` | Type-checks and builds it, which fails on a broken link. Nothing is published. |
| A stable release tag, `vX.Y.Z` | Builds the site from the tag and deploys it, with that version and its changelog. Pre-releases don't deploy. |
| A run by hand from the **Actions** tab | Builds and deploys the branch or tag you pick: `main` to publish a docs fix before the next release, a tag to publish that release again. |

So the live docs always describe the latest stable release. `just release` pushes the tag, and the docs follow without another step.

Deploys run in the GitHub environment `docs`, which only `main` and `v*` tags may use and which holds two secrets: `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN`. A deploy without them fails and says so. To make the token, create one in Cloudflare from the **Edit Cloudflare Workers** template, limited to the account and to the `habibium.com` zone, then run `gh secret set CLOUDFLARE_API_TOKEN --env docs` and paste it.

The first deploy creates the Worker, the DNS record for the host in `wrangler.jsonc` and its certificate.

To serve the site from another address, change `SITE_URL` in `src/consts.mjs`, the route in `wrangler.jsonc`, the environment's `url` in the workflow and `DOCS_URL` in `web/src/lib/source.ts` together.

To deploy from your own machine instead: `pnpm --dir site run deploy`, after `pnpm --dir site exec wrangler login`.
