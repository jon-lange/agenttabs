# AgentTabs

**One browser. A hundred agents.**

Coding agents change your UI all day and mostly check it by reading the DOM. The DOM can say "Saved" while the screen shows nothing. AgentTabs lets every agent look at what it built, in one shared browser.

An agent opens its preview, acts, and checks the result in one call:

```sh
agenttabs run -s my-task --url http://localhost:5173 \
  fill 'label=Name' Ada  click 'role=button[Save]'  expect '#toast' 'Saved Ada'
```

It gets back the text a person can actually read, and a picture of it. If a style change cuts the message off, the call fails and says why:

```
clipped: the text is in the DOM but only 6% of it is visible, cut by p#toast overflow:hidden 480x6
```

Add `--save saved.test.json` and the same steps become a test that runs without a model. `agenttabs test tests/ --junit results.xml` runs a whole folder in parallel and writes a report for your CI. A test passes only if the text was really seen on screen. When one fails you get the picture, the picture from the day you saved it, and the difference.

## Try it

From the checkout on Apple silicon, use Rust 1.89 or newer. If you already have Chrome or a Playwright Chromium headless shell, skip the first two lines.

```sh
scripts/chromium.sh
export AGENTTABS_BROWSER="$PWD/target/chrome-headless-shell-mac-arm64/chrome-headless-shell"
cargo run --release --example swarm
```

Ten separate programs each get their own copy of a small app. Each breaks the layout, catches it, sees it, fixes it, and proves the saved test fails again when the bug returns.

Look in `target/slice/` for the pictures. The demo also builds the CLI at `target/release/agenttabs`.

## For your agents

- `agenttabs see -s NAME` shows what is on screen: address, controls with references, text.
- Every agent picks its own session name. Sessions never share cookies, storage or pages, and every reply names the page it came from.
- An idle page stays open, so a half-filled form or an unsaved draft is still there on the next call. After 30 minutes without a call the session is closed. The next call then does nothing and says so, until you open the address again.
- Long-lived programs talk JSON lines through `agenttabs rpc`. Rust programs use the `agenttabs` crate.

`agenttabs help` lists everything.

## How does it compare with Playwright?

Apple M5 Max, macOS 26.7.3, Chromium 159.0.8154.6, AgentTabs 0.2.0 and Playwright 1.62.1, five trials per workload.

Both tools shared one browser across clients. Each check saved a name and verified the confirmation. The table shows the median of each trial’s median check time.

| Workload | AgentTabs | Pooled Playwright |
| --- | ---: | ---: |
| 10 clients, page already open | 49.9 ms | 99.9 ms |
| 10 clients, fresh page | 107.9 ms | 175.2 ms |
| 100 agents pausing between checks | 57.3 ms | 102.8 ms |

The 10-client runs exclude each client’s first check. With 100 agents, AgentTabs also used 14% less CPU per check and 16% less memory on average. Build times varied too much to tell which tool slowed builds less. See [ledger entries 16 and 26](LEDGER.jsonl).

Playwright also tests Firefox and WebKit. AgentTabs only drives Chromium.

## Status

Early. Tested on macOS with Chromium 159. What was tried, what it gained and what failed is in [LEDGER.jsonl](LEDGER.jsonl).

[Security and private reporting](SECURITY.md) · [Apache-2.0](LICENSE)
