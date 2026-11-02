# Cay website

The website for [Cay](https://cay.vercel.app), a personal agent for Windows that runs on your own PC.

Plain HTML and CSS, no build step and no dependencies. The font is Urbanist (SIL OFL 1.1), served from `assets/fonts`.

## Run it locally

Any static file server works, for example:

```
npx serve .
```

## Deploy

Hosted on Vercel's free plan. `vercel.json` turns on clean URLs (`/download` instead of `/download.html`) and sets security headers.

Pushing to `main` deploys it, but only when something in `website/` changed.

## When the first release ships

- Point the "Launching soon" buttons at the GitHub release.
- Add GitHub links back once the repository is public.
- Replace the speed targets with measured numbers.
