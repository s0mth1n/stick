# Where Stick stands (30 December 2026)

Work on Stick is paused. This page says where it was left and how to pick it up again.

## What it is

Stick is a personal assistant that talks over Telegram and runs on one small computer. The current program is the Rust workspace in `rust/`. The Python program in `backend/` is the older version it replaced, and the Android app in `android/` is built but has never been run on a phone.

## What is built and how far it is tested

- [docs/CAN-DO.md](docs/CAN-DO.md) lists what Stick can and can't do. Every "Missing" item there is built. What is not built is left out on purpose: phone calls and texts, control of a phone, and paying for things.
- [docs/TESTED.md](docs/TESTED.md) says how each part was tested and how deeply: automated tests, live runs on real models, and what was only tried against a stand-in.
- [docs/COMPARISON.md](docs/COMPARISON.md) compares Stick with other open-source assistants. Of 124 rows, 114 are built, 1 is partial, 1 is not built and 8 are left out on purpose.
- [docs/SIDE-BY-SIDE.md](docs/SIDE-BY-SIDE.md) has the head-to-head runs against other agents and the hosted-model scores.
- [PROVENANCE.md](PROVENANCE.md) credits every idea taken from another project.

The full test suite passes on main, apart from one test that only passes when it is not run as root (`tools_verifycode::tests::a_script_runs_on_a_copy_and_a_broken_one_stops_at_three`). The GitHub `ci` workflow passes on main.

## Latest real-model results (NVIDIA's free API, run on GitHub)

- **Qwen 4 35B, on 30 December's main:** everyday checks 14 of 14, questions about his past 4 of 4, advice that uses what he said before 6 of 6, and the side-by-side run passed.
- **GLM 5.3 Flash, partial:** the advice run scored 5 of 6 with the look-up and 0 of 6 without it. The sixth timed out because the free tier was slow. The other three runs (everyday, past questions, side by side) were cancelled when work paused, so GLM is unmeasured there.

## Unfinished

- **Branch `skill-after-outside`, not merged.** A skill learned after reading a page or message someone else wrote waits for approval as a draft. Its own test passes, but the full suite and the GitHub jobs did not finish before the pause. Run both before merging it.
- **Branch `where-looked`, a stale copy.** It is an earlier copy of work that is already on main as `where-looked-2`. Nothing in it needs merging.
- **Branch `bench-recall-many`, not merged and not meant to be.** It holds a benchmark workflow that would download the LongMemEval set. That download is not allowed in this setup.
- **Row 87 in COMPARISON (native Gemini and Bedrock) is partial.** It has only been tried against a stand-in server.
- **LongMemEval memory score:** not measured.
- **Android app:** never run on a phone.

## What only the owner can do

- Add a Gemini or Bedrock key as a GitHub repository secret, if row 87 should be tested for real. The NVIDIA key is already a secret.
- Run the Android app on a phone.
- Decide whether phone calls and texts, phone control or payments should ever come in. Today they are left out by choice.

## How to pick it up again

1. Build and test from `rust/`: `cargo test --locked --no-fail-fast`. Expect only the root-only failure named above when run as root.
2. Finish `skill-after-outside`: run the full suite and the GitHub `ci` jobs (tests, real-models, live-browser, proofs, office-files), then merge it.
3. Rerun the hosted-model checks from the Actions tab (workflow `hosted-model.yml`, model `z-ai/glm-5.3-flash`, which `both`) at a quiet hour, when the free tier answers fast.
4. After each round, update docs/TESTED.md, docs/CAN-DO.md and PROVENANCE.md.
