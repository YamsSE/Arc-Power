# ADR 0003: Website hosted on Vercel at arcpower.app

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

`arcpower.app` (primary) and `arcpower.xyz` (backup) are owned at Vercel and
already delegated to Vercel nameservers. The site's `og:url`, `og:image` and
the root `README.md` website link originally pointed at the GitHub Pages host.

## Decision

- Host the site as Vercel project `arc-power-website` with Root Directory
  `website`: it is Git-linked to `YamsSE/Arc-Power` (production branch `main`,
  preview deployments enabled), so pushes to `main` auto-deploy production and
  other branches get preview deployments. Manual deploys use the pinned CLI
  `npx --yes vercel@69.10.0 deploy --prod` from the repo/worktree root.
- Make the apex `arcpower.app` the primary/canonical host and `arcpower.xyz`
  the backup host; both apexes are attached to project `arc-power-website` and
  serve identical content from the same deployment. `www.arcpower.app` and
  `www.arcpower.xyz` each return a 308 redirect to their own apex.
- Point `og:url`, `og:image`, `<link rel="canonical">` and the `README.md`
  website link at the primary apex `https://arcpower.app/`. Social previews
  use the stable absolute primary-apex URLs because preview deployment URLs
  are per-deploy and may be protected or noindex.
- Ignore local Vercel CLI link state with `.vercel/` in `.gitignore`.
- The first cutover was CLI-only; the project is now Git-linked to
  `YamsSE/Arc-Power` (root directory `website`, production branch `main`,
  preview deployments on).

## Alternatives Considered

- **GitHub Pages only** - keeps the existing workflow but leaves
  `arcpower.app` and `arcpower.xyz` without a site.
- **Both hosts without a canonical apex** - the same page stays reachable on
  two host names with no declared canonical host (resolved instead by naming
  `arcpower.app` canonical and keeping `arcpower.xyz` as an identical-content
  backup).
- **Vercel Git integration or an Actions deploy workflow** - initially
  deferred; the Vercel Git integration is now linked (see Decision), GitHub
  Actions is not used for deploys.

## Consequences

- `.github/workflows/pages.yml` still deploys `website/` to GitHub Pages until
  it is retired, so the GitHub Pages host coexists with the two Vercel apexes
  and the GitHub Pages copy also carries the primary-apex `og:` tags.
- The page injects the Vercel Web Analytics and Speed Insights scripts via
  `/_vercel/*` paths; those paths are served only on Vercel, so the GitHub
  Pages copy 404s them harmlessly until `pages.yml` retires.
- Production publishes automatically on pushes to `main` through the Vercel
  Git integration; manual pinned-CLI deploys from the repo/worktree root
  remain available.
- `--force` domain moves require a human.

## Redeploy

The project's Root Directory is `website` and it is Git-linked to
`YamsSE/Arc-Power`: pushes to `main` auto-deploy production and other
branches get preview deployments.

For a manual deploy, start from any worktree root (not `website/`) that can
check out the release to publish:

```powershell
git -C <worktree> switch main
git -C <worktree> pull --ff-only
npx --yes vercel@69.10.0 deploy --prod --yes --project arc-power-website --scope arc-power --cwd "<path to worktree root>"
```

Use `--dry` instead of `--prod --yes` to inspect the uploaded file list
without deploying. `--cwd` must be the repo/worktree root because the
project's Root Directory is `website`; passing the `website/` directory
fails with `...\website\website does not exist`. `.vercel/` link state is
local to each directory and git-ignored, so a fresh worktree or clone is not
linked; `--project arc-power-website` targets the project explicitly without
it.
