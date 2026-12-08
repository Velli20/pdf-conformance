# pdf-conformance

Renders PDF test corpora with [Safe-PDF](https://github.com/Velli20/safe-pdf), compares the
pages with a PDFium reference, and writes the evidence needed to start a fix: images,
differing regions, the drawing calls and text in each region, the PDF features used, error
chains with backtraces, and failure clusters. pdf.js and WebKit are drawn next to failing pages
for context, so a page where PDFium is the odd one out stands out. Failures are filed as issues
in the Safe-PDF repository.

## Quick start

The harness builds Safe-PDF's crates from `safe-pdf/` in this repository: a symlink to your
Safe-PDF checkout, or a clone. CI checks Safe-PDF out there at the commit under test.

```sh
ln -s ~/safe-pdf safe-pdf                            # or: git clone https://github.com/Velli20/safe-pdf
# PDFium corpus: compared against the official golden images it ships, no setup needed.
cargo conformance fetch --corpus pdfium              # or: --root ~/pdfium_tests
cargo conformance run   --corpus pdfium              # add the same --root if you used one

# pdf.js corpus: has no golden images, so it needs a PDFium library.
cargo conformance setup-pdfium                       # once; builds PDFium from official sources
cargo conformance fetch --corpus pdfjs --links       # --links also downloads linked test files
cargo conformance run   --corpus pdfjs
```

Then open `target/conformance/<corpus>/index.html`, or start from
`target/conformance/<corpus>/TRIAGE.md`.

`fetch` clones a corpus at its pinned revision from its upstream repository.
An existing checkout passed with `--root` is used as it is, and `fetch` says
when its revision differs from the pinned one.

## Context renderers

PDFium alone decides whether a page passes and which issue a failure belongs to. Pages that fail
against it are also drawn by context renderers, and Safe-PDF's image is scored against each:

- **pdf.js** (`--pdfjs <dir>` or `PDFJS_DIST`): an unpacked
  [`pdfjs-dist`](https://www.npmjs.com/package/pdfjs-dist) package, run in the same headless
  Chrome as the web renderer (see [Web renderer](#web-renderer) for finding Chrome). CI
  downloads the version pinned in the workflow and checks its integrity; locally, unpack a
  release yourself.
- **WebKit** (`--webkit-images <dir>`): pages drawn with Apple's PDFKit, which Safari shows PDFs
  with. PDFKit runs only on macOS, so the pages are rendered beforehand by
  `pdfkit/render.swift` into `<dir>/<PDF path relative to the corpus root>/pN.png`:

  ```sh
  swiftc -O -o pdfkit-render pdfkit/render.swift
  ./pdfkit-render --corpus target/conformance/corpora/pdfium --out webkit/pdfium
  ./pdfkit-render --corpus target/conformance/corpora/pdfium --out webkit/pdfium-web --annotations
  ```

  Renders sized within 2 pixels of the reference are scaled to it; others are reported.

Both draw annotations and form fields only for the web renderer's report, as PDFium does. A
context renderer *agrees* with Safe-PDF when their images differ within the run's tolerance. A
page is reported as `reference_outlier` (counted as expected, not filed as an issue, while still
keeping its images and `summary.md` so the viewer's *Reference outlier* filter and `TRIAGE.md`
list it) when any of these holds:

- **Context consensus:** both pdf.js and WebKit render and agree with Safe-PDF within tolerance.
- **Reference gibberish text:** every differing region is page-content text where PDFium
  extracted gibberish (control characters, replacement characters, private-use code points, raw
  CIDs in IPA/phonetic blocks, or symbol noise) while Safe-PDF extracted clean readable text,
  corroborated by at least one context renderer (or on strong gibberish alone when no context
  renderer ran; never when a context renderer ran and disagreed).
- **Non-embedded Identity CIDFont fallback:** the document uses a non-embedded `Type0` font with
  `Identity-H` or `Identity-V` encoding (where PDFium maps raw CIDs into a substitute font's
  glyph IDs and renders garbled or blank text even with `/ToUnicode`), every differing region is
  clean page-content text in Safe-PDF, and at least one context renderer closely matches Safe-PDF
  while strongly disagreeing with PDFium.

Context images are written only for pages exceeding the tolerance against the reference
(`pN-pdfjs.png`, `pN-webkit.png`); `repro` and `verify` never use them.

## References

| Corpus | Default reference | Needs |
|---|---|---|
| `pdfium` ([pdfium_tests](https://pdfium.googlesource.com/pdfium_tests)) | Golden PNGs shipped with the corpus (`--reference goldens`) | Nothing |
| `pdfjs` ([pdf.js](https://github.com/mozilla/pdf.js) `test/pdfs` + `test_manifest.json`) | PDFium library (`--reference pdfium`) | `setup-pdfium`, or `--pdfium <lib>` / `PDFIUM_LIBRARY` |

- **Goldens.** The goldens are written by PDFium's `pdfium_test` at 72 dpi. The
  harness prefers the Skia variants, which match Safe-PDF's rasterizer. Goldens
  include annotations and form fields, but Safe-PDF's compared render is page
  content only, so annotation rectangles are not compared. CI therefore runs
  both corpora with `--reference pdfium`, which renders every PDF without
  annotations or form fields; goldens stay the zero-setup local default.
- **`setup-pdfium`.** It clones depot_tools from chromium.googlesource.com and
  syncs PDFium from pdfium.googlesource.com, both at pinned revisions. It then
  builds a shared library into `target/conformance/pdfium-build/`. The first run
  downloads several GB (sources plus Google's pinned clang, gn and ninja) and
  takes a while. Reruns resume or finish quickly. On macOS it needs the Xcode
  command line tools.
- **No prebuilt downloads.** The harness never downloads prebuilt PDFium binaries.

## Web renderer

`--renderer web` checks the browser stack instead of the Skia renderer: `pdf-web` draws
the page content on a Canvas 2D (`pdf-graphics-web`), and its annotation layer
(`crates/pdf-web/js`) draws annotations and form fields over it, as in the web viewer. The
reference is PDFium's render of page content, annotations and form fields, so annotation areas
are compared too.

```sh
cargo conformance run --corpus pdfium --renderer web --reference pdfium
cargo conformance render <pdf> --renderer web            # one page
```

- **Needs.** A Chrome or Chromium installed on the machine (found in the usual places, or
  `--chrome <path>` / `CHROME_PATH`), the `wasm32-unknown-unknown` target and
  `wasm-bindgen-cli 0.2.100`. Nothing is downloaded. Set `CONFORMANCE_CHROME_NO_SANDBOX=1`
  where Chrome's sandbox cannot start, such as CI containers.
- **How it runs.** By default, the run builds Safe-PDF's `examples/web-canvas` with
  `cargo xtask web-canvas --profile release` (or serves a prebuilt directory passed with
  `--web-pkg` / `CONFORMANCE_WEB_PKG`), serves it with a harness page on a loopback
  port, and starts one headless Chrome. Each page worker opens its own tab, renders the page
  fitted to the reference size (one CSS pixel per reference pixel), and screenshots it over the
  DevTools protocol. The worker's time limit covers the tab; a killed worker's tab is closed, and
  Chrome is relaunched when it stops answering.
- **Reports.** The web renderer writes its own report to `target/conformance/<corpus>-web/`
  with its own baseline (`harness/baselines/<corpus>-web.json`), viewer (`/pdfium-web/` on
  Pages) and issues. Its signatures carry `[web]` after the status (`mismatch: [web] …`), so
  they never merge with the Skia renderer's clusters. `show`, `accept` and `read-diff` take
  `--renderer web`. `issues` and `repro` take report names such as `--corpus pdfium-web`.
- **Evidence.** Draw lists, glyph bounds and content-stream listings come from the Skia
  pipeline's trace of the same page content; annotation differences have no draws.
- **Annotation differences.** Differing pixels inside an annotation's rectangle (grown by 2 px;
  where annotations overlap, the later one in `/Annots` owns the pixel) are grouped into
  regions apart from page content. Each such region is labelled with the annotation's kind:
  its subtype (`Stamp`, `FreeText`, `Ink`, `Link`, …) or, for widgets, the form field it
  presents: `Widget (checkbox)`, `Widget (radio)`, `Widget (push button)`, `Widget (text)`,
  `Widget (multiline text)`, `Widget (combo box)`, `Widget (list box)` or
  `Widget (signature)`. Page content decides the signature when it differs; a page whose
  only differences are in annotations clusters as
  `mismatch: [web] <class> / annotation <kind>`. `summary.md` gives the share of pixels
  differing inside annotations, and `TRIAGE.md` tallies failing pages and regions per
  annotation kind.
- **CI.** On `main`, the PDFium corpus is rendered by both renderers.

## Pixel snapping and text rasterization

PDFium and Safe-PDF rasterize sub-pixel edges and text differently, so fine lines, image borders,
and glyph edges differ on many pages. Neither render is wrong:

- PDFium snaps axis-aligned rectangles, hairlines, and image destination bounds to integer device
  pixels and draws text from cached glyph masks (snapping each glyph's origin to whole pixels
  vertically and quarter pixels horizontally, with heavier coverage on small text).
- Safe-PDF (and Canvas 2D / pdf.js / WebKit) anti-aliases fractional coordinates and fills exact
  glyph outlines at their exact positions.

To separate sub-pixel snapping from real rendering bugs, pixel comparison accepts:

- **1 px displacement & local blend (`displaced`, `within_local_blend`)**: pixels whose color lies
  on a blend segment present in the other image's 3x3 neighbourhood (both directions), tolerating
  0.5–1 px snapped edges, resampled image fringes, and colored anti-aliased edges.
- **Local energy conservation (`local_energy_match`)**: pixels whose 5x5 binomial weighted
  average matches within tolerance when either both sides contain an edge or the flat side's
  color appears in the other side's 3x3 neighbourhood. This accepts 1 px snapped solid rules
  vs. 2 px anti-aliased lines and subtle 1 px seams inside solid fills, while still rejecting
  missing 1 px lines, merged 1 px gaps, 2 px shifts, wrong hues, and flat fills replacing patterns.
- **Glyph rasterization (`tolerate_glyph_rasterization`)**: when a page still exceeds the
  tolerance, Safe-PDF's glyph bounds (grown by 1 px) are re-checked using symmetric contrast
  ranges (handling dark-on-light and light-on-dark text) and local blend-line hue consistency
  (handling colored text), widened by `GLYPH_COVERAGE_SLACK` (40%, in `src/compare.rs`). Accepted
  pixels are drawn yellow.

Missing or extra glyphs, wrong glyphs or colors, merged barcode gaps, and shapes off by more than
a pixel still count.

## Commands

```sh
cargo conformance run --corpus pdfjs --filter issue1       # or --case <id> [--page N]; --case repeats
cargo conformance show --corpus pdfjs <case-id>            # print a case summary
cargo conformance run --corpus pdfjs --read-only           # only open documents and count pages
cargo conformance reference-reads --corpus pdfjs              # cache PDFium page counts once
cargo conformance run --corpus pdfjs --read-only --reference-reads target/conformance/corpora/pdfjs/reference-reads.json
cargo conformance read-diff --corpus pdfjs --base <reads.json>  # compare reads with an earlier run
cargo conformance accept --corpus pdfjs                    # record the last run as the baseline
cargo conformance repro <issue key or case id>             # rerun an issue's cases, no setup needed
cargo conformance verify <issue key>                       # exits 0 once no case fails that way
cargo conformance render <pdf> [--page N]                  # one local PDF, no corpus needed
cargo conformance render <pdf> --all-pages                 # every page, in parallel (--jobs)
cargo conformance run --corpus pdfium --renderer web       # browser stack with annotations
```

`render` runs pages of any PDF through the same worker as `run`: the first page, each
`--page N` (the flag repeats) or every page with `--all-pages`, `--jobs` at a time. It writes
each page's Safe-PDF image and content-stream graph, one `summary.md` covering every page and a
`report.json` array to `target/conformance/render/<file>/`. It prints how long each Safe-PDF
step took and exits non-zero when any page fails. Pass `--reference <png>` to compare a single
page against an image such as a PDFium render. Otherwise it compares against
`--pdfium <lib>`, `PDFIUM_LIBRARY` or the `setup-pdfium` build when one exists.

`run` schedules every page as its own job: it first reads each document, then renders the
selected pages of all documents on `--jobs` workers, so the pages of a long document render
side by side.

## Fixing an issue

Every conformance issue carries a key such as `conf2-98ff16df22ee`.

```sh
cargo conformance repro conf2-98ff16df22ee
```

`repro` reads the published report on GitHub Pages, checks out only the PDFs of that
issue at the corpus revision the report used, downloads the PDFium images of their failing
pages, and reruns those cases against the images. It needs neither a corpus checkout nor a
PDFium build, so it also works in cloud sessions. Results land in
`target/conformance/<corpus>/` as for `run`. The issues repository is read from the `origin` of
`safe-pdf/` and the published reports from this repository's `origin`; pass `--repo owner/name`
or `--pages-repo owner/name` otherwise.

When the published reports do not hold an issue's cases, `repro` takes the cases from the issue's machine-readable summary (through `gh`) and reruns
them without reference images. That still shows whether a crash, timeout or error is gone, and
`render` gives the image to compare by eye.

`verify` does the same as `repro` and is the done check for a fix. It exits non-zero while any
case still fails with the issue's signature, and also when a case now fails with a different
signature, such as a timeout that became a wrong render. Pass `--allow-different` to accept
that.

The `fix-conformance-issue` skill in the Safe-PDF repository describes the whole loop for
agents. The fix and its unit test land in Safe-PDF.

## Reading the images

- `pN-compare.png`: reference | Safe-PDF | diff. Diff colors: red = ink missing in Safe-PDF,
  blue = extra ink in Safe-PDF, magenta = hue differs, orange = same hue but different
  intensity (shape), yellow = anti-aliasing, 1 px displacement/snapping or glyph rasterization
  (see [Pixel snapping and text rasterization](#pixel-snapping-and-text-rasterization); tolerated),
  pale blue hatching = annotation area (not compared), gray = matching.
- Region classes: `missing_ink` / `extra_ink` = one renderer drew nothing there;
  `color_shift` = same shapes, different color; `reshaped` = both drew but glyph shapes or
  geometry differ; `offset` = same content shifted by a few pixels. With the web renderer, a
  region inside an annotation also names its annotation kind (see
  [Web renderer](#web-renderer)).
- `pN-regionK.png`: reference | Safe-PDF crops of region K, enlarged.
- Region pixels are `[x0, y0, x1, y1]` from the top-left. Page space is PDF user space
  `[left, bottom, right, top]`.
- Draw `#n` is the n-th Safe-PDF backend call on the page. Bounds are device pixels after
  clipping. Colors print as `#RRGGBB`.
- `pN-content.txt` lists the page's content stream operators. `report.json` has full
  backtraces and worker stderr.
- `pN-streams.txt` lists the content streams the page can draw through its resources: Form
  XObjects, Type 3 fonts with their glyph procedures, tiling patterns and soft masks, each
  under the stream that draws with it. `↻ cycle` marks a stream that leads back to one
  already being drawn. It is read from the resources without rendering, so it is there for
  crashes and timeouts too.
- The summary's "Safe-PDF render" line gives the time of each step and how much replay work
  the recording holds. Safe-PDF first records the page (`safe-record`), then replays the
  recording onto the raster (`safe-replay`). A step reported as "did not finish" is where a
  timeout or crash happened. The replay cost counts every replay of nested pattern cells and
  masks, so a large cost with deep nesting explains a slow replay.

## Statuses and signatures

Each failing page (or document) gets a signature, and failures sharing a signature form a
cluster, filed as one issue.

- **Errors** (`read_error`, `render_error`): the innermost error message, with numbers and
  quoted resource names such as `'F0'` normalized, plus the crate and enum variant whose
  `#[error]` template produced it, for example
  `render_error: … @ pdf-canvas::PathRequired`.
- **Mismatches**: the class of the most telling differing region and the paint of the
  Safe-PDF draw call there (shading type, tiling pattern, image format, blend mode, soft
  mask), for example `mismatch: extra_ink / fill (tiling pattern)`.
- **Crashes and timeouts**: the panic location, the time limit or the memory limit, with the
  worker stage.
  Safe-PDF's stages are `safe-read`, `safe-streams` (the content-stream graph),
  `safe-record`, `safe-replay` and `safe-trace`. A stage of the harness itself (`inventory`,
  `compare`, `regions`, `write`) is labelled `harness` rather than `crash`.
- **`font_substitution`**: every difference on the page is text, in a document that uses
  non-embedded fonts. Renderers substitute such fonts differently, so these pages are
  expected to differ. They are counted in TRIAGE.md and the viewer but are not failures.
  They are still filed, as `low-priority` issues grouped by region class
  (`font_substitution: <class> / text (non-embedded font)`), because the face Safe-PDF picks
  can be wrong.
- **`reference_outlier`**: the page differs from PDFium, but PDFium is the outlier — either
  because both pdf.js and WebKit agree with Safe-PDF, because PDFium extracted gibberish text
  while Safe-PDF rendered clean text, or because PDFium misrendered a non-embedded `Identity-H`/`Identity-V`
  CIDFont while Safe-PDF and a context renderer agree. Counted as expected and not filed as an
  issue, while keeping its images and `summary.md` for inspection in `index.html`.

## Output

`target/conformance/<corpus>/`:

- `index.html`: viewer with side-by-side, swipe, onion-skin and diff views,
  and filters by status, signature and baseline change (`j`/`k`, `1`–`4`).
  `index.html#case=<id>&page=<n>` opens one page; the address follows the selection.
- `TRIAGE.md`: failures clustered by signature, largest first, after any pages that took
  at least 5 s to render (not failures, but likely performance regressions) and, for the
  web renderer, a table of annotation kinds with differences
- `index.json`, `results.json`: machine-readable run data
- `cases/<id>/summary.md`: the entry point for fixing one case; alongside it
  are `report.json`, `pN-*.png` images, `pN-content.txt`, `pN-streams.txt` and
  `objects.txt`

Workers run in separate processes. A crash, panic or timeout is therefore
recorded with its stage and stderr, and it does not stop the run. A worker is also killed
once its resident memory passes `--memory-limit` (3072 MiB by default, 0 for none; checked
through `/proc`, so Linux only) and recorded as a crash with `memory limit exceeded`, so a
runaway read cannot exhaust the machine and take the run down with it.

## CI

`.github/workflows/conformance.yml` checks both corpora on Linux against the PDFium library
(`--reference pdfium`), so the pdfium corpus is compared without annotations and includes
PDFs that have no goldens.

- **Triggers:** Safe-PDF's `conformance-dispatch.yml` sends a `repository_dispatch` for every
  pull request (`safe-pdf-pr`: pr, head_sha, base_sha) and every push to its `main`
  (`safe-pdf-main`: sha). Pushes to this repository, a nightly schedule and manual runs (with a
  Safe-PDF ref) check Safe-PDF's `main` the same way. The `target` job resolves the commit, and
  every job checks Safe-PDF out into `safe-pdf/` at it.
- **Corpora:** the `corpus` job fetches each corpus once at its pinned revision, collects
  PDFium's document-open outcomes into `reference-reads.json`, and caches both for every job,
  the macOS one included.
- **Build:** the `build` job compiles the harness once (and on `main`, `web-canvas` once) and
  passes the binaries to `reads`, `conformance` and `issues` as workflow artifacts.
- **Reads (every run):** the `reads` job runs both corpora with `--read-only` and
  `--reference-reads`, opening every document with Safe-PDF and comparing page counts with the
  cached PDFium outcomes without re-running PDFium. Each run uploads the report as the
  `reads-<corpus>` artifact. Runs on `main` commits publish `reads.json` to the `reads` branch
  (via `save-reads`) and also cache it under the Safe-PDF commit.
- **Pull requests:** the reads are compared with the base commit's, fetched from the `reads`
  branch (or Actions cache). Only when the base commit has no baseline yet does `build` also
  compile a pre-warmed base binary so `reads` can generate the base commit's reads without a
  cold dependency rebuild.
  `cargo conformance read-diff --corpus <corpus> --base <reads.json>` writes `read-diff.md` and
  `read-diff.json`. A document regresses when Safe-PDF no longer opens it, crashes or times out
  on it, or newly counts a different number of pages than PDFium; the reverse is an
  improvement. When anything regressed or improved, `read-comment` posts one comment on the
  pull request and updates it on later pushes (also once nothing differs any more). The
  `conformance/reads` commit status shows the run on the pull request. Pull requests are never
  failed.
- **Rendering (`main` commits):** the `pdfkit` job renders the first pages of both corpora with
  PDFKit on macOS and caches the renders by corpus revision and `pdfkit/render.swift`. The
  `conformance` job then renders both corpora with the Skia and web renderers, compares every
  page with PDFium and draws failing pages with pdf.js and the PDFKit renders. PDFKit only
  draws the first 10 pages and opens no password-protected document, so pdf.js cases past page
  10 or with a password show no WebKit render. Reports are uploaded as `conformance-<report>`
  artifacts with a job summary.
- **Issues (`main` commits):** `cargo conformance issues --corpus pdfium --corpus pdfjs
  --corpus pdfium-web --corpus pdfjs-web` files, updates and closes issues in Safe-PDF
  (`--repo`, or `CONFORMANCE_ISSUES_REPO`). When the pdf.js corpus was not rendered, its
  read-only report (`reads-pdfjs`) is used in its place.
- **Published viewer:** runs on `main` commits deploy the viewers to this repository's GitHub
  Pages, <https://velli20.github.io/pdf-conformance/>. Issues link straight into it
  (`#case=<id>&page=<n>`) and embed its images.
- **Trust:** pull request runs build code from the pull request, possibly from a fork. They get
  no secrets and save no caches. Only `status-start`, `read-comment` and `issues` mint a token
  for Safe-PDF, and they run no pull request code (`issues` only runs on `main` commits). The
  `corpus` job builds the harness against the pull request's base commit.
- **GitHub App:** a GitHub App installed on both repositories, with *Issues*, *Pull requests*
  and *Commit statuses* write access on Safe-PDF and *Contents* write access here (to receive
  dispatches). Its id and private key are the `CONFORMANCE_APP_ID` and `CONFORMANCE_APP_KEY`
  secrets of both repositories.
- **Gating later:** add `repository_dispatch` to `FAIL_ON_EVENTS` and render pull requests to
  fail them on render regressions against the baselines.
- **Issue lifecycle:**
  - One issue per cause across both corpora, labelled `conformance`, `conformance:<corpus>`,
    `area:<crate>` when the error's crate is known, and `crash`, `harness`, `regression`,
    `reference-disputed` or `low-priority` (font substitution) where they apply. At most 15 new
    issues per run; the rest follow in later runs, worst status first, so font-substitution
    issues come last.
  - Each body opens with an alert and a table of facts, links the suspect source line in
    Safe-PDF (GitHub shows it as a snippet), shows one case's images from Pages, lists the
    cases with viewer, summary and PDF links, gives the `repro` and `verify` commands, and ends
    with a JSON block for agents.
  - A hidden `conformance-state` comment holds the issue's key and, per corpus, its cluster
    size and how many full runs in a row it was absent:
    - **Open:** the body is rewritten silently when the cluster changes or when its links
      point to another Pages location (as after the move from Safe-PDF's Pages). A comment is
      posted only when new documents join the cluster or it shrinks by a quarter or more.
    - **Absent from two full runs in a row:** closed as completed.
    - **Closed as completed:** reopened if the failure comes back.
    - **Closed as not planned:** never touched again.
  - Issues without that comment (including those filed before it existed) are ignored.
  - Runs limited with `--filter`, `--case` or `--page` never close issues. Read-only runs
    (the pdf.js reads, when its render is missing) file and refresh issues but never count a failure as absent, so they
    do not close issues either.
  - Preview locally with `cargo conformance issues --corpus pdfium --corpus pdfjs --repo
    owner/name --pages-repo owner/name --dry-run`. Bodies are written to
    `target/conformance/issues/`.
- **Prebuilt dependencies on CI:** the workflow downloads the pinned prebuilt
  `pdfium-linux-x64` from bblanchon/pdfium-binaries (`chromium/7881`, verified by SHA-256) and
  `pdfjs-dist` from the npm registry (verified against its published integrity). Local
  tooling never downloads them.
- **Bootstrapping baselines:** run the workflow manually with `accept` checked, download the
  `conformance-baseline-<report>` artifacts, and commit them as
  `harness/baselines/<report>.json`. Until a baseline exists, regressions are reported but
  nothing is labelled `regression`.

## Baselines

`harness/baselines/<corpus>.json` records the expected status and mismatch of every
page. `run` exits non-zero only on regressions against it, or on new crashes
and timeouts.
