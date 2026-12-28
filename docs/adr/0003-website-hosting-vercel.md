# ADR 0003: Website hosted on Vercel at arcpower.xyz

- Status: Accepted
- Date: 2026-12-28
- Related: [GitHub Pages workflow](../../.github/workflows/pages.yml),
  [website/](../../website/index.html)

## Context

The Arc Power website is a plain static site in `website/`: 36 tracked files
(`index.html`, `style.css`, `script.js`, the 8 existing files in `assets/` and
the 25 screenshots in `assets/shots/`), no build step and no `package.json`.
Today it is published only by `.github/workflows/pages.yml` to GitHub Pages
at `https://yamsse.github.io/Arc-Power/`.

`arcpower.xyz` is owned at Vercel and already delegated to Vercel nameservers,
but no Vercel project serves it yet. The site's `og:url`, `og:image` and the
root `README.md` website link still point at the GitHub Pages host.

## Decision

- Host the site as Vercel project `arc-power-website`: production deployments
  publish `website/` from `main` with the pinned CLI
  `npx --yes vercel@69.10.0 deploy --prod`.
- Make the apex `arcpower.xyz` the canonical host; `www.arcpower.xyz` returns
  a 308 redirect to the apex.
- Point `og:url`, `og:image` and the `README.md` website link at the apex.
  Social previews use the stable absolute apex URLs because preview
  deployment URLs are per-deploy and may be protected or noindex.
- Ignore local Vercel CLI link state with `.vercel/` in `.gitignore`.
- The first cutover is CLI-only: no Vercel Git integration yet.

## Alternatives Considered

- **GitHub Pages only** - keeps the existing workflow but leaves
  `arcpower.xyz` without a site.
- **Both hosts without a canonical apex** - the same page stays reachable on
  two host names with no declared canonical host.
- **Vercel Git integration or an Actions deploy workflow** - deferred; the
  first cutover stays a manual pinned-CLI deploy.

## Consequences

- `.github/workflows/pages.yml` still deploys `website/` to GitHub Pages until
  it is retired, so two hosts coexist and the GitHub Pages copy also carries
  the apex `og:` tags.
- The page injects the Vercel Web Analytics and Speed Insights scripts via
  `/_vercel/*` paths; those paths are served only on Vercel, so the GitHub
  Pages copy 404s them harmlessly until `pages.yml` retires.
- Production publishing is a manual CLI step until CI is added.
- `--force` domain moves require a human.

## Redeploy

Start from any worktree that can check out `main` at the release to publish
(the website directory is `website/` inside that worktree):

```powershell
git -C <worktree with main> switch main
git -C <worktree with main> pull --ff-only
npx --yes vercel@69.10.0 deploy --prod --yes --project arc-power-website --create-if-missing --cwd "<path to website dir>"
```

`.vercel/` link state is local to each directory and git-ignored, so a fresh
worktree or clone is not linked; `--project arc-power-website` targets the
project explicitly without it.
