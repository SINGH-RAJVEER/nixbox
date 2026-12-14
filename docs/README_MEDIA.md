# README screenshots and demos

Use the app itself, not mockups. Use the same theme and window size across the stable and Nightly captures, and label each clip with its release or immutable Nightly tag.

| Asset | Capture |
| --- | --- |
| Stable hero | Desktop app showing a nixpkgs search with real package results. |
| Stable detail | Installed packages or the build queue showing a completed operation on a disposable configuration. |
| Stable walkthrough | Search for a package, choose a target, and follow the result. Keep the clip under 30 seconds. |
| Nightly preview | Demonstrate one verified Nightly-only feature on its exact pinned build. Candidate: Quick install and Sync, on a disposable NixOS VM. |

The [README media workflow](https://github.com/SINGH-RAJVEER/nixbox/actions/workflows/readme-media.yml) captures the first desktop shots as review artifacts. Inspect them before adding an image to the README: no empty results, crash dialogs, personal usernames, machine names, private flake URLs, or authentication prompts. The automated capture uses a disposable configuration and does not install packages or run a rebuild. Use a disposable NixOS VM for footage involving a real system change.

Keep one prominent screenshot near the top, with useful alt text. Put additional screenshots and a linked MP4 underneath so the README stays easy to scan. Label Nightly footage visibly; don't use it to advertise a stable feature.
