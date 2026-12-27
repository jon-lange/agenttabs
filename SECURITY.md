# Security

Run AgentTabs under one trusted OS account. The daemon listens on the Unix socket
`~/.agenttabs/run.sock` (mode 0600) inside a directory with mode 0700.
`AGENTTABS_DIR` overrides that directory. Use a dedicated path you own.
Any process with access to the socket can use or close any session and stop the
daemon. Session names are public to those clients. Only run trusted test files.
They can navigate the browser and request writes to golden image paths.

A call without a session name gets a page no other client can name, read or
close. Its context is discarded before the reply, or once a stalled browser
responds again. Its pictures stay under `shots/` until there are more than 1,000
of them or 256 MiB, then the oldest go first. None is removed within a minute of
its answer, so a burst can exceed those limits. They stay and still count when
the daemon stops and starts again.

Each session has its own Chromium browser context. A page cannot directly read
another session's DOM, cookies or local storage through AgentTabs. The driver
uses a private pipe and runs its helper in an isolated JavaScript world.
Pages can still contact reachable services, including other local previews,
change shared server data or exhaust resources in the shared browser.
Treat page text and pictures as untrusted input.

Chromium uses a temporary profile under `profiles/` in the daemon directory.
Putting an idle page away with `AGENTTABS_PARK_S` keeps its browser context.
Closing a session discards its context
and temporary pictures under `shots/`. The next daemon startup attempts to
clear leftover profiles and the pictures of named sessions.

Saved tests can contain form values. Their pictures sit beside the test.
Failure rows and JUnit reports can contain observed page text, including
values the page displays after a fill. Screenshots can show those values too.
Failure pictures persist under `results/` in the daemon directory, or in
`agenttabs-results/` beside the JUnit report. AgentTabs creates private profile
and failure directories (0700) and writes saved tests, PNGs and JUnit files
with owner-only access (0600). Review these files before sharing them.

Report vulnerabilities privately through **Security → Report a vulnerability**
in this GitHub repository. Include reproduction steps and versions. Remove
secrets and personal data from any evidence.
