# AgentTabs

**Your coding agents share one browser. You keep the tests.**

AgentTabs is a Rust CLI for testing web apps in parallel. Each agent gets a separate Chromium session for its preview, with its own cookies and storage.

In one command, an agent can fill a form, click **Save**, and check what appeared on screen. Add `--save` and CI can replay the test without an LLM.

## Both pages passed the text check. Which would you ship?

| Before the CSS change | After the CSS change |
| --- | --- |
| ![The team form shows a green confirmation that reads Saved Ada.](docs/images/agenttabs-saved.png) | ![The same form shows a thin green line where the confirmation should be.](docs/images/agenttabs-clipped.png) |
| `expect` passes | `expect` fails with `clipped` |

`read '#toast'` returned `Saved Ada` on both pages. On the right, CSS squeezed the message into six pixels. `expect` caught it and returned a screenshot with this error detail.

```json
{
  "kind": "clipped",
  "observed": "Saved Ada",
  "by": "p#toast overflow:hidden 480x6"
}
```

## Run the ten-client demo

You’ll need an Apple silicon Mac, Rust 1.89+, and Chrome or Chromium.

```sh
git clone https://github.com/jon-lange/agenttabs.git
cd agenttabs
cargo run --release --locked --example swarm
```

Ten scripted clients each break and fix a separate copy of the [demo app](demo/app/index.html). Each saved test should **pass, fail, then pass again**. Find screenshots and `results.json` in `target/slice/`.

<details>
<summary>Need Chromium on an Apple silicon Mac?</summary>

From the repository root, install the headless browser used in CI.

```sh
bash scripts/chromium.sh
export AGENTTABS_BROWSER="$PWD/target/chrome-headless-shell-mac-arm64/chrome-headless-shell"
cargo run --release --locked --example swarm
```

</details>

## Save a test for your own app

Install the CLI from the repository root.

```sh
cargo install --locked --path .
```

Here’s how to check the form above if it’s running on `localhost:5173`.

```sh
mkdir -p ui-tests
agenttabs run \
  --url http://localhost:5173 \
  --save ui-tests/team.test.json \
  fill 'label=Name' Ada \
  click 'role=button[Save]' \
  expect '#toast' 'Saved Ada'
```

The page and its storage are given back when the command ends, and the screenshots stay. To go on with the same page in a later command, name a session with `-s team`, unique to each agent, and release it with `agenttabs close -s team`.

After a pass, review the saved JSON and PNG before committing them. The JSON includes form values.

Replay it locally against the same URL.

```sh
agenttabs test ui-tests/team.test.json
```

In CI, set `PREVIEW_URL` to your running app and replay the folder in parallel.

```sh
agenttabs test ui-tests/ --url "$PREVIEW_URL" \
  --jobs 4 --junit results.xml
```

A failure exits with code `1`. When both screenshots are available, `agenttabs-results/` holds the saved image, current image, and diff.

## Paste this into `AGENTS.md`

> For UI changes, use `agenttabs` on this worktree’s preview. Pass `--url` for a one-off check. To go on with a page across commands, name a session (`-s`, unique to you), pass `--url` only in the first command, and close it afterwards. Reproduce the user’s steps and check the outcome with `expect`. Only claim visual confirmation when that step returns `"checked": "visual"`. Show the screenshot. For a bug fix, use `--save` and replay the test.

If your preview exposes `<meta name="build" content="abc123">`, use `--build abc123` with `run` or `test` to wait for that build before acting.

Look at a page with `agenttabs see --url http://localhost:5173 --shot view`, or at an open session with `agenttabs see -s team --shot view`. See `agenttabs help` for all commands.

## How does it compare with Playwright?

Each tool ran ten clients in one Chromium browser. Each client saved a name and captured the confirmation. The benchmark independently checked the text, screenshot pixels, and form submission.

| Workload | AgentTabs | Pooled Playwright |
| --- | ---: | ---: |
| [Open page](results/mac/race-20261226-223650-11984.json) · median check time | **49.9 ms** | 99.9 ms |
| [Fresh page](results/mac/race-20261226-223733-15199.json) · median check time | **107.9 ms** | 175.2 ms |
| Open page · peak memory | **383 MiB** | 654 MiB |

These [recorded results](LEDGER.jsonl) cover five interleaved trials per tool on an Apple M5 Max with macOS 26.7.3, Chromium 159, AgentTabs 0.2.0 and Playwright 1.62.1. Times are medians of trial medians excluding each client’s first check. Memory is the median peak for the driver and browser combined.

## Current limits

AgentTabs is in early development and drives Chromium only. Use it with trusted local clients. Anyone with access to the daemon can control any session. See [Security](SECURITY.md).

An idle page of a named session stays open for 30 minutes, with its unsaved state. After that, or after a crash, calls do nothing and say why until you open the address again. Start each saved test from a reproducible state.

A picture check waits for images that are still loading where it looks. It cannot see them in an iframe from another origin, in a closed shadow root or behind a canvas. There, check for text that appears once they are ready.

## Where we're headed

Our [goal](docs/MISSION.md) is 100 coding agents testing their changes while your laptop stays responsive.

Found a page that passed despite a visible bug? [Share a minimal example](https://github.com/jon-lange/agenttabs/issues/new).

[Apache 2.0](LICENSE)
