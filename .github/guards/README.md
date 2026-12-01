# Repository guards

Every `*.sh` file in this folder runs in CI's `guards` job
(`.github/workflows/ci.yml`) on every pull request and every push to
main, including a pull request that changes only documents, which skips
every other job's steps. A guard that looks at the whole repository
belongs here, so that a document cannot bring back what it keeps out.

A guard:

- takes seconds: no build, no `cargo`, no `pnpm install`, nothing from
  the network;
- runs from the repository's root with `bash`, and fails by exiting with
  a status other than 0;
- says what it found where the reader will see it, one line per finding,
  as a GitHub annotation: `echo "::error file=$path,line=$line::…"`;
- also runs on a computer as it is: `bash .github/guards/<name>.sh`.

Each guard runs to the end even when another one failed, so one round
shows every finding.
