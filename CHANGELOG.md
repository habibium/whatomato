# Changelog

## [0.13.0] - 2026-12-22

### Features

- **server:** Bring an expired connection back when its key is replaced with a new expiry (087ae0c)
- **web:** Ask when a new access key expires, and offer one to an expired connection (13459c6)

### Documentation

- Replacing a key to change its expiry or bring an expired connection back (6939b3b)

## [0.12.0] - 2026-12-22

### Features

- **server:** Let agents send files of up to 100 MB through an upload link (7f6671e)
- **cli:** Send an attachment in pieces of 8 MB and go on after a cut (7b63a24)

### Documentation

- Sending large files (7263d80)

### Maintenance

- Load a release's files into Cloudflare's cache once the new version answers (e9794ba)
- **server:** Take whatsapp-core v0.3.0 (82fdbe7)

## [0.11.2] - 2026-12-20

### Features

- **web:** Link to the website from the side navigation (9539f18)
- **web:** Take the logo on the sign-in and sign-up pages to the home page (e26fd71)
- **site:** Show signed-in visitors the home page when a link brings them to it (b0152bc)

### Bug Fixes

- **site:** Ignore the generated changelog page again (f4a8346)
- **web:** Open the installed app at /messages (55dd08e)

### Documentation

- **site:** Retake the app window shots with the Website link (6cfcea8)

## [0.11.1] - 2026-12-20

### Features

- **server:** Send / with a query string to plain / (6ccbad1)
- **site:** Move the marketing pages to the app's host, leaving the docs host to the docs (0588b86)

### Documentation

- Say where the marketing pages are built, served and deployed (53399e1)

## [0.11.0] - 2026-12-20

### Features

- **site:** Add a layout for pages outside the docs (743a30f)
- **site:** Add a home page at / (9d05c66)
- **site:** Add an AI agents page (ba892c4)
- **site:** Add a security page (1886ea4)
- **site:** Add a self-hosting page (bd28cc5)
- **site:** Run each page's moment from its own module (e2b06d4)
- **site:** Add a share image for the new pages (1e9df7c)
- **site:** Add word-by-word headings, a scroll scene and GSAP motion to the pages outside the docs (a35913d)
- **site:** Cut the home page to a hero, an approval scene and two short sections (7ee0b03)
- **site:** Cut the AI agents page to a setup scene, the limits and the command (e9fd8e9)
- **site:** Cut the security page to one statement and two short sections (06cb651)
- **site:** Cut the self-hosting page to a Compose scene and the requirements (d6ef9b4)
- **web:** Send / to the app when signed in and to sign-in otherwise (85a9cfc)
- **web:** Ask for the password twice when signing up (7f4330c)

### Bug Fixes

- **site:** Fit the new pages to phone widths and readable contrast (28ed55a)
- **site:** Name the product in headings and give every section a picture (e335b81)
- **site:** Mark screenshot frames so they count as the section's picture (1698d34)
- **site:** Keep sections between 1024 and 1279 filled, and two screens on phones where they stack (17d9d44)
- **site:** Keep the schedules and hosting sections near one screen on phones (6f5395b)
- **site:** Keep a picture in the hosting section on phones (e52e651)
- **site:** Keep the space before inline labels and links (bea5c2a)
- **site:** Let the agent steps grow with their pictures on phones (ae0cbfe)
- **site:** Fetch only the screenshot of the theme on screen (87663b9)
- **site:** Say the hosted instance runs the image you would host, not that an account moves (d01cee4)
- **site:** Say HTTPS and SMTP are needed past a local trial (5c7f719)

### Performance

- **site:** Lazy-load the footer mark and the hero cards (8cfa7ac)

### Refactoring

- **site:** Share the star count script (29ef67c)
- **site:** Mount the moments by data-moment and load their modules (d5de080)

### Documentation

- **site:** Add app window and card shots for the new pages (b0250db)
- **site:** Add narrow shots of agent, password and about sections (1441102)
- **site:** Add a shot of the password prompt before linking (2d5123d)
- **site:** Describe the home page and the pages outside the docs (831c8dc)
- **site:** List the shots the new pages use (c1ea4ae)
- Point agents at the pages outside the docs (16c5535)
- **site:** Say a passkey copies no kept messages to an agent (25848f4)
- **site:** Retake the approval cards and add narrow request and History shots (1d2d66d)
- **site:** Describe the shorter pages, their motion and the new shots (143941f)
- Confirm the password when creating an account (04bf54a)

### Maintenance

- **site:** Add the Gabarito font (99b0d6d)
- **site:** Fit row lists, terminals and screenshot frames to their content (c6b6dd1)
- **site:** Wrap code on phones and mark standalone links as tap targets (66c0e67)
- **site:** Add GSAP for the pages outside the docs (b36607a)

## [0.10.0] - 2026-12-17

### Features

- Add a script to install the CLI (af2ca7f)
- Wait for the next message in a chat (5c4fd59)
- **cli:** Wait for the next message (334a306)
- Seal kept messages to each reading connection (4561e73)
- Seal kept messages to an owner key (fe5195c)
- Ask for the password when copying kept messages (1d233b8)

### Bug Fixes

- Wait for a message in the order it was kept (e25cc85)
- Limit wrong passwords on a password change and rewrap the owner key in its transaction (0155055)

### Documentation

- Describe installing the CLI from a release (b15ff77)
- Waiting for the next message in a chat (daeaed1)
- A wait follows when a message was kept (0d77276)
- Kept messages are sealed to each connection (c93ef54)
- Say who can open kept messages (d2d6ffc)

### Maintenance

- Publish prebuilt CLI binaries on release (054561c)

## [0.9.1] - 2026-12-13

### Bug Fixes

- The image copies the cli crate the workspace lists (27db9a5)

## [0.9.0] - 2026-12-13

### Features

- The device authorization grant (eca1d97)
- The device code consent page (c3133cc)
- **cli:** Sign in and call the tools (3dde0cd)

### Bug Fixes

- Keep the device decision on screen after approval (3233888)
- Only the Whatomato CLI can start a device sign-in (4af3f40)

### Documentation

- How to use the command line (c45aa2e)

### Maintenance

- whatsapp-core from its v0.2.0 tag (b5c81e5)
- The changelog spaces its versions and keeps tool names in lower case (fb371bd)

## [0.8.0] - 2026-12-01

### Refactoring

- The WhatsApp layer comes from whatsapp-core (c7b73d3)

### Documentation

- A page on whatsapp-mcp, for using WhatsApp with AI apps without a server (89046cb)

### Maintenance

- whatsapp-rust 0.8.0 from crates.io (1a189b7)
- whatsapp-core from its v0.1.0 tag (9e7c4f0)

## [0.7.0] - 2026-11-30

### Features

- Agents see who reacted to a message, and react to one with react_to_message (bfa06c3)

### Documentation

- Reading chats, approvals, MCP tools and limits cover reactions (b47fbcf)

## [0.6.0] - 2026-11-29

### Features

- The side navigation links to the documentation (7556885)
- A passkey can stand in for the password wherever it's asked for again (769bf71)

### Bug Fixes

- An agent can open a picture or file it sent (85f868a)
- A file too old to open says so, and the phone is asked for it only when WhatsApp dropped it (a00e633)

### Documentation

- The README links to the documentation site (e8d094f)

### Maintenance

- Format the passkey re-check with nightly rustfmt, as CI does (0b9f674)

## [0.5.1] - 2026-11-26

### Features

- The app links to the documentation from its footer, Settings and the Agents page (c0b0628)

### Bug Fixes

- An agent can send a file of up to 16 MB as base64, not only one of about 45 KB (99279fa)
- Schedule again opens a sent message switched on, so saving it schedules it instead of filing it under Off (a5e3a88)
- An expired connection says it can't be renewed, instead of suggesting a new key brings it back (4395049)
- The message help text moves a time with a plain minus, which the variables accept (c007fd8)
- The activity log names the reading and attachment tools instead of calling them unknown (5216086)

### Documentation

- The README matches the code on two-step code limits, reading, approval emails and pictures and files (5af960c)
- A documentation site in site/, built with Astro Starlight and deployed to Cloudflare by its own workflow (423ec5d)

### Maintenance

- Pass clippy 1.100, which CI runs (ce43a68)
- The docs deploy on each stable release, or by hand, and every other change only builds them (d8c496b)

## [0.5.0] - 2026-11-22

### Features

- Owners can keep every chat's history, the phone's included, and choose how far back each agent reads (b077e3d)
- Agents can open the pictures and files in chats they read, and send their own (a9bdeed)

## [0.4.1] - 2026-11-18

### Bug Fixes

- A reply refused because the server has reading off says so, instead of sending the owner to a chat setting that can't help (affe635)
- An agent changing its own schedule isn't told the schedule now belongs to it (48d8207)

### Maintenance

- Concurrency checks read through a pool of their own runtime, not one already shut down (9fbf24a)

## [0.4.0] - 2026-11-18

### Features

- Agents can read the chats you allow, from a short window of kept messages (c98c4f3)
- A read switch in the permission editor, with what is kept said plainly (c1b68d4)
- An agent can answer a message it read, quoting it (004be82)
- Messages Whatomato sends to a readable chat are kept with the rest (c0566ff)
- An agent sees who a message tags and can tag people in a group (e2e6a59)

### Bug Fixes

- A chat rule's controls take their own line when reading is offered (0a8dacb)
- A grant that reads nothing is stored as before, so an older version still reads it (83b1cf7)
- A sender WhatsApp names only by LID gets its number from the chat or the address book (54e16cb)
- A tag the owner took out of the text before approving isn't sent (2a50142)
- A warning in the permission editor sits under its choice instead of over the next control (93e76b1)

### Documentation

- Reading chats, what it keeps and how to turn it on (9bb0442)

## [0.3.0] - 2026-11-16

### Features

- Apps such as Claude and ChatGPT connect by signing in, with no access key (2789c11)
- A browser notification when an agent needs your approval, and open pages show the request at once (f96c2a0)

### Bug Fixes

- Update Claude Code setup instructions to include scope parameter in command (2efc040)

## [0.2.1] - 2026-11-16

### Maintenance

- **server:** The agent rate limit tests no longer fail on a slow machine (0a22fda)

## [0.2.0] - 2026-11-16

### Features

- The permission rules and tables for letting AI agents use an account (ce168f0)
- What an AI agent can do with an account, one operation per tool (1e8b32d)
- The owner's side of agent access: create and manage connections, answer approvals, read the activity log (299bc2d)
- An Agents page to connect an AI agent and choose what it may do (a2dfc89)
- An MCP endpoint at /mcp, so AI agents can use an account with an access key (1ebfe91)
- Approve what an agent asks to send, manage a connection, and see what agents did (7109487)
- MAX_LINKED_ACCOUNTS caps how many WhatsApp accounts an instance holds (4dc69a7)
- The Agents pages say when a request's connection is paused, when the server is full, and that pausing holds an agent's scheduled messages (f701204)

### Bug Fixes

- An agent's limits hold for its schedules and for calls made at the same moment (446a5b9)
- A schedule belongs to whoever last decided what it sends, and an agent holds at most 50 (f8eabc3)
- A chat added to an agent's permissions starts no higher than "Ask me first", and other rough edges on the Agents pages (9fbd233)
- Approving a change to a schedule that has changed since is refused, and a change that changes nothing takes nothing over (57b51bd)
- Unlinking waits for WhatsApp to reconnect, tries twice and logs why the phone wasn't told (5afa3aa)
- With only selected chats, an agent sees schedules and history for those chats alone (d98bc00)

### Documentation

- Add a self-hosting section to the README: Compose, HTTPS, upgrades and backups (ffe7b7c)
- Agent access in the README: connecting an agent, permissions, approvals, limits and what is stored (79c44d7)
- The Agents pages and the README say that a schedule an agent changed is its own, and that an agent holds at most 50 (0b7d30c)

## [0.1.5] - 2026-11-12

### Features

- {{sunrise}} and {{sunset}}, and moving any time by minutes, hours or days (9c18322)

### Bug Fixes

- Give the memory from password hashing back after each sign-up and sign-in (7147ffd)

## [0.1.4] - 2026-11-08

### Features

- Send at sunrise or sunset, or minutes before or after, moving with the sun each day (4b4d6a9)

## [0.1.3] - 2026-11-08

### Features

- **web:** Duplicate a message, opening the form with every field as it was (c7b61bf)
- Pick the days of the week straight away, plus last day of the month, nth weekday and yearly schedules (cd00e12)

### Bug Fixes

- **web:** Highlight variables in text that's already there when a dialog opens (7bc50dd)

## [0.1.2] - 2026-11-07

### Features

- Variables like {{first_name}} and {{date}} in messages, suggested as you type, highlighted, and filled in as each goes out (62965b7)

## [0.1.1] - 2026-11-07

### Features

- **web:** A product shell with a side nav, and every screen reworked to read as finished (0e6db5c)
- **email:** Show the Whatomato logo in every email (a0906de)
- Contacts from the phone, picked and shown by name, with their pictures (3fd1874)

## [0.1.0] - 2026-11-05

### Features

- Replace the TypeScript app with the Rust rewrite (ec586d4)

## [0.1.0-alpha.9] - 2026-11-05

### Features

- The scheduler: scheduled messages, templates, delivery history and send now (8c1fd5b)
- **web:** Messages, templates and history pages, with a shared header (4b09b8d)

### Documentation

- Say how scheduling behaves, and that message text is stored unencrypted (553f252)

## [0.1.0-alpha.8] - 2026-11-04

### Features

- **server:** Shut down gracefully on SIGTERM and Ctrl-C (7f80424)
- **server:** Keep Signal keys, sessions and the linked device in Postgres (4630d54)
- **server:** Model a WhatsApp account's link status and its transitions as a pure function (cb4a65b)
- **server:** Refresh an expired pair code and back off restarts of a crashed client (6e931f9)
- **server:** Run each WhatsApp account in a supervisor task, kept in AppState from boot to shutdown (dcb5763)
- **server:** Email the owner on WhatsApp link changes, and keep a takeover or ban stopped across restarts (159afe0)
- **server:** The WhatsApp API: status, link, cancel, pause, resume, unlink, groups and a test message (8f95435)
- **server:** Let only the holder of an advisory lock run WhatsApp clients, so deploys hand over cleanly (a6827f9)
- **server:** Pulse WhatsApp presence daily, and forget the keys on a logout that arrives while paused (8bc52df)
- **server:** Fetch the WhatsApp Web version once a day for every client, keeping the last that worked (1fbde62)
- **web:** The WhatsApp page: link by QR code or phone number, then pause, reconnect, unlink, see groups and send a test message (cdc91b5)
- Keep paused WhatsApp accounts linked with a weekly reconnect, and say how a link ended (26f6b45)

### Bug Fixes

- **server:** Answer a repeated JID in get_tc_tokens, and keep a new LID's first created_at within a batch (92082e2)
- Keep library logs at warn by default, since the WhatsApp library logs phone numbers at info (72344ef)

### Documentation

- Cover WhatsApp in the README: what's stored, the ban risk, deploys and restores (0fffda4)

### Maintenance

- **server:** Reword a passkey doc comment that stable clippy flags (d08a39e)
- Relicense the project under AGPL-3.0-only (75e6072)
- Run clippy on stable in check-rust, as CI and the image build do (911112a)
- **server:** Check PgStore against upstream's in-memory store with seeded random operations (be4a6aa)
- **server:** Keep the WhatsApp spike as an example for checking the library against a real phone (e4322bf)
- Tell clippy that WhatsApp and WebAuthn are names, not code (fc549eb)

## [0.1.0-alpha.7] - 2026-11-01

### Features

- **server:** Keep whatsapp-rust's app-state, protocol and secret state in Postgres (1399407)
- Rename the project to Whatomato, with its logo (dac176e)

### Bug Fixes

- **deps:** Update rustls, rustls-webpki, webpki-roots, ctutils and tokio (0fc0e04)

## [0.1.0-alpha.6] - 2026-10-31

### Features

- **server:** Add password re-check and security alert emails (339c56f)
- **web:** Add security settings page and password confirmation dialog (905fea3)
- **server:** Rate-limit auth writes per client IP (a85167e)
- **server:** Key the IP rate limit on CLIENT_IP_HEADER when set (1eb84d7)
- **server:** Sweep refilled keys out of the IP rate limiter (d810fbc)
- **server:** Limit sign-in attempts per account (9037a1d)
- **server:** Limit password re-checks per user (781e9c6)
- **server:** Reject breached passwords at sign-up (0c18679)
- **server:** Reject breached passwords on reset (c6eeb3e)
- **web:** Add a helper that reads Retry-After (bbef4d5)
- **web:** Say when sign-in is rate-limited (cc7af11)
- **web:** Say when sign-up is rate-limited (320f47f)
- **web:** Say when an emailed-link request is rate-limited (abb2cc2)
- **web:** Say when a password reset is rate-limited (957c97e)
- **web:** Say when resending the verification link is rate-limited (05f7c9c)
- **web:** Say when email verification is rate-limited (0f6a4cd)
- **web:** Say when a password re-check is rate-limited (9968f07)
- **server:** Add passkey and passkey ceremony tables (1eeaf15)
- **server:** Add passkey registration (2828769)
- **server:** List and remove passkeys (aec5902)
- **server:** Sign in with a passkey (35c2cfa)
- **web:** Add passkey WebAuthn helpers (569047b)
- **web:** Sign in with a passkey (c4ff145)
- **web:** Manage passkeys in security settings (9bcbcfd)
- **server:** Add an AEAD cipher for secrets at rest (26695a1)
- **server:** Read ENCRYPTION_KEY into the app state (226ee15)
- **server:** Add tables for two-step verification (7af34b7)
- **server:** Start two-step verification setup (3caecc5)
- **server:** Turn two-step verification on with a first code (a3ac03c)
- **server:** Turn two-step verification off (ed734f6)
- **server:** Replace recovery codes on request (58079b7)
- **server:** Finish a sign-in with a second factor (c8715d3)
- **server:** End pending second-factor sign-ins on password reset (a617dcb)
- **server:** End pending second-factor sign-ins when it is turned off (71327b4)
- **server:** Sweep expired second-factor challenges hourly (f60294b)
- **web:** Add an authenticator code field (269eb0e)
- **web:** Add the second step of signing in (ced3c3e)
- Ask for the second factor at sign-in (bf0ef72)
- **web:** Show new recovery codes once, with copy and download (73e9d2c)
- **web:** Add the authenticator app setup dialog (7eb7f2e)
- **web:** Add the two-step verification settings section (c8f1185)
- **web:** Put two-step verification on the security page (b701e81)
- **web:** Say when a code or passkey sign-in is rate-limited (1e75cde)

### Bug Fixes

- **server:** Limit second-factor codes per account across sign-ins (69efbcd)
- **server:** Email the owner when a sign-in runs out of codes (b0b4e48)
- **server:** Expire pending two-step setups after 15 minutes (b7d2b00)
- **server:** Sweep expired two-step setups hourly (689809a)
- **server:** Delete a pending two-step setup after five wrong codes (30b2d1e)
- **server:** Count enable codes toward the per-account code limit (67c1dad)
- **server:** Take the account lock while saving a pending two-step key (ba8a1cd)
- **server:** Turn on only the key the confirming code was checked against (eaa83cb)
- **server:** Give each security alert a remedy that works for it (7cbb58e)
- **server:** Link the new-passkey alert to the security settings (564b2ff)
- **server:** Email the owner after a recovery-code sign-in (1ef56d7)
- **web:** Say when turning on two-step verification is rate-limited (24b2fc4)
- **web:** Explain an ended two-step setup and offer to start again (f6bc3d5)
- **server:** Cap wrong second-factor codes per account, not every code (1982ac1)

### Documentation

- **server:** Document the 429 on auth writes in OpenAPI (a51c73f)
- Document rate limits, CLIENT_IP_HEADER and the breached-password check (78593f5)
- Document passkeys (1b8e3bf)
- Document ENCRYPTION_KEY (1e24d2d)
- Document two-step verification (0dfbf12)
- Document the second-factor code limits and alerts (e435b88)
- Describe the daily cap on wrong second-factor codes (c46502a)

### Maintenance

- **server:** Cover the per-IP limit on auth writes (3d72728)
- **server:** Cover the per-account sign-in limit (353c307)
- **server:** Cover breached passwords at sign-up and reset (5aa7d90)
- **server:** Drive passkey ceremonies with a software authenticator (bb24f0e)
- **server:** Cover two-step verification end to end (49ab4c5)
- **web:** Drop a doc comment that restates the component name (06d4dff)
- **server:** Keep sent emails for tests to read (676f2e2)
- **server:** Limit second-factor codes per account across sign-ins (37c7995)
- **server:** Alert the owner once when a sign-in runs out of codes (45a5a8a)
- **server:** Expire a pending two-step setup after 15 minutes (53b145b)
- **server:** End a pending two-step setup after five wrong codes (ce403a8)
- **server:** Refuse to turn on a key that replaced the checked one (980c2e2)
- **server:** Render every security alert with its own remedy (f8bba87)
- **server:** Email the owner after a recovery-code sign-in only (c8486d6)
- **server:** Cap only wrong second-factor codes (fd74f46)

### Other

- Merge passkeys into rewrite

Passkey re-checks go through the rate-limited confirm_password, which
now takes the app state. (1ede79b)
- Merge two-step verification into rewrite

Sign-in keeps the per-account rate limit ahead of the lookup and now
answers with the two-factor union. Settings show two-step verification
above passkeys, and the session-holding test helper lives on TestApp. (af922f7)

## [0.1.0-alpha.5] - 2026-10-29

### Features

- Expose application version in Vite config and update footer to display version (d66fb25)
- **server:** Add email verification, sign-in and password reset (7d6f0aa)
- **web:** Add sign-in, email verification and password reset pages (ca20bf3)

### Documentation

- Document auth configuration and account behaviour (0aaf152)

### Maintenance

- Run server tests against Postgres (f0c7584)

## [0.1.0-alpha.4] - 2026-09-28

### Features

- Add version field to health check response and OpenAPI schema (2fc0eee)

### Refactoring

- Remove unused import (95d1afa)

### Other

- Remove eyebrows (52cb63a)

## [0.1.0-alpha.3] - 2026-09-16

### Maintenance

- Move version and edition to workspace root (5e13337)
- Add compression and caching headers for web assets (4185851)

## [0.1.0-alpha.2] - 2026-09-16

### Features

- **web:** Add site frame, section index and wordmark for the new design (9a4691f)
- **web:** Redesign the marketing homepage (771e98d)
- **web:** Add password field with inline reveal and attached status (6810eb5)
- **web:** Redesign the auth layout and signup form (552499b)
- **web:** Set trigger mode to fixed for TanStack Devtools (e9b509b)
- Implement 404 (ab362e2)

## [0.1.0-alpha.1] - 2026-09-14

### Features

- Implement authentication routes and UI components for sign-in and sign-up, including form validation and user feedback (8fdac2a)
- Setup vite proxy (e1012a2)
- Integrate anyhow for error handling in main function and update dependencies (9e735c7)
- Add OpenAPI generation and update run command in bacon.toml (759e30e)
- Add OpenAPI types generation command and update dependencies in package.json (3317681)
- Integrate @tanstack/react-query and openapi-fetch for API handling (f1361e7)
- Setup db pool and AppState (4a3321a)
- Add AppError (c860255)
- Create auth module, and add signup handler (785800a)
- Enhance error handling with ErrorBody schema and validation details (6a040bf)
- Integrate argon2 for password hashing and add password module (a936c02)
- Add Internal error variant to AppError for better error handling (ae6f9d8)
- Implement user model and insert function for user registration (38bf499)
- Implement signup (c16b303)
- Add signup ui (147e2b6)
- Add health endpoint (a5cdccb)
- Create config module (23dd74f)
- Add CI workflow for Rust and Web projects (4981139)
- Add Dockerfile, release workflow, and changelog configuration (acc9453)
- Move the stylex and astryx (595382e)
- Imeplement theme toggle (3537579)
- Enhance release workflow for pre-releases and version validation (22e7ba3)

### Bug Fixes

- **lint:** Fix rust lints (417c17c)

### Refactoring

- Update Vite configuration and remove wrangler.jsonc (dfe442d)
- Remove unused import in main.rs (f06ae9b)
- Move the api routes to lib (a3cdf9c)
- Simplify validation and error handling in signup process (e2c7b4d)
- Rename AuthRequest and AuthResponse to Credentials and UserResponse (fe7181d)

### Documentation

- Add AGENTS.md for skill loading instructions and reference in CLAUDE.md (b9db80c)
- Update README.md for clarity and add new commands (543d68a)

### Maintenance

- Start fresh (2cd0e0c)
- Init (1968c10)
- Setup workspace for apps (aaef8ad)
- Init tanstack start web project (c1246d7)
- Setup turborepo (90db9de)
- Update web packages (cf872a6)
- Init shadcn (0793ac7)
- Use react swc (2ee62c5)
- Init hono app (c603113)
- Add better-auth package and update dependencies in pnpm-lock.yaml (8b106af)
- Add VSCode configuration files for extensions and editor settings (30a12f5)
- Format codebase (650fefa)
- Init rust workspace (30012bd)
- Update package manager version and clean up pnpm-lock.yaml by removing unused dependencies (86a7ccd)
- Add new dependencies including @tanstack/react-form, next-themes, sonner, and zod in package.json and pnpm-lock.yaml (13f5231)
- Scaffold project (a743d2c)
- Setup hello world server (289aefb)
- Update tracing filters (ea96d84)
- **docs:** Add utoipa boilerplate and basic scalar docs (2d45c82)
- **docs:** Utilize utoipa-axum (9742e1c)
- Simplify dev and preview scripts in package.json by removing port specification (04cfdd5)
- Update configuration files and improve type imports (48fd2f1)
- Add vite plugin, and scripts to auto generate API types (e8de581)
- Update gen api types script (cd19f5d)
- Add scroll anchor configuration to bacon.toml (a64772e)
- Install whatsapp-rust (85865ef)
- Add justfile and mprocs configuration (5626a57)
- Add db deps (008d231)
- Add example .env (16c714d)
- Update dependencies in Cargo.lock and Cargo.toml, removing unused packages (d545bc1)
- Install shadcn components, zod, and tanstack form (994596f)
- Serve static web content using tower (2da48a9)
- Update sqlx cache (8d40fb3)
- Update pnpm setup action to version 2 and adjust configuration (fe155e8)
- Update CHANGELOG.md (dd4195f)
- Format README (8c71052)
- Update Dockerfile, and justfile (6c99f12)

### Other

- Update .gitignore (0a769cf)
- Update package.json (10eb32f)
- Update pnpm-workspace.yaml (0f7342e)
- Update .gitignore (69b4718)
