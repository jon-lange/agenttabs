# Cold check CPU at 5145520

Apple M5 Max, macOS 26.7.3, Chromium headless shell 159.0.8154.6, Rust 1.100.1 release, Node 26.14.0. One-minute load 1.29–2.21. Five batches per variant, reversing order each batch after three warmups per browser. Each baseline check opened a fresh context in a running daemon, loaded demo/app over loopback, filled Name, clicked Save, verified the visual toast and one matching POST, then closed.

Mean CPU milliseconds from macOS proc_pid_rusage at CDP boundaries, including reaped children. The driver, proxy and server are excluded. SystemInfo.getProcessInfo identified processes and agreed within 0.02 ms on mean renderer CPU at capture. Of 75 checks, 70 had a next context boundary for teardown.

| Phase | Daemon | Browser | Renderer | GPU | Network | Total |
|---|---:|---:|---:|---:|---:|---:|
| Context | .02 | .92 | 0 | 0 | .02 | .95 |
| Target | .02 | 1.96 | 0 | .18 | .19 | 2.35 |
| Attach | .03 | .29 | 0 | .10 | .01 | .42 |
| Through Page.enable reply | .05 | 2.22 | 24.93 | .25 | .11 | 27.56 |
| Remaining setup | .08 | .15 | .49 | .04 | 0 | .75 |
| Navigate through load | .52 | 4.77 | 6.03 | .98 | 1.45 | 13.75 |
| Wait for firstPaint | .06 | .76 | 6.26 | .67 | .02 | 7.77 |
| Actions and observation | .30 | 1.81 | 5.88 | .34 | .45 | 8.77 |
| Screenshot | 0 | 1.15 | 1.18 | .62 | .03 | 2.99 |
| Confirm and verify | .45 | .12 | .45 | .01 | .02 | 1.05 |
| Teardown | .20 | 1.96 | .36 | .34 | .37 | 3.22 |
| Total | 1.72 | 16.11 | 45.57 | 3.52 | 2.66 | 69.58 |

Direct checks averaged 65.88 ms. Separating overlapping paint and actions and querying process info added 5.6% CPU and 18 ms elapsed. Sampling without the paint barrier or process query added 0.44 ms CPU over 60 checks.

One renderer per check kept its PID across navigation. By the first Page.getFrameTree reply, before any domain setup, the renderer had consumed 24.25 ms CPU (50 checks). This includes blank document initialization. A Chromium fork sharing pristine initialized state across fresh sandboxed processes could save at most that component, about 37%. Prelaunch alone moves the cost.

| Experiment | Checks per arm | CPU ms, control → variant |
|---|---:|---:|
| Paused autoattach at final URL | 75 | 66.47 → 60.99 |
| Omit Network.enable, losing diagnostics | 75 | 66.47 → 63.76 |
| Substitute loadEventFired, losing loader identity | 60 | 66.23 → 66.10 |
| Reopen target → same-origin empty document, same session | 75 | 62.95 → 34.61 |

Waiting for setup replies before debugger resume timed out. Queueing setup before resume passed an inline helper probe and console event check in 50 checks. Removing the probe listener failed verification.

Across five sets of ten retained contexts, summed physical footprint immediately after closing targets averaged 39 MiB, empty pages 293 MiB and live pages 289 MiB. Empty pages retained all ten renderer PIDs. No cold candidate qualified for the paired race.
