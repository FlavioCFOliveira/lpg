# CLAUDE.md: lpg-bench

`lpg-bench` is the benchmark framework of `CLAUDE.md`, "Quality frameworks": a high-precision measurement and profiling tool, built on Apache Lucene's benchmark module and luceneutil, that measures the real performance (CPU, RAM, I/O and other resources) of `lpg` and of each of its components, alone and together, and shows from data where `lpg` can improve. It reads the same datasets as the test framework. Optimisation decisions rest on its figures, so every report shows the data as it is:

- Every mean comes with its standard deviation, `n` and coefficient of variation.
- Every comparison gives its p-value; when p > 0.05, the report says "no significant difference".
- Dropped runs are counted, and failed or refused tasks are listed.
- An unavailable metric is shown as unavailable, with its reason; it is never estimated.
- Noise warnings and probe overhead are shown next to the figures they affect.
- A checksum mismatch voids the figures of that run.
- Regressions are shown as prominently as gains.
- The cost of Bolt is a `compare` of one build with two values of `bolt.transport`, never two separate runs. State the transport with every Bolt figure.
- A Bolt result with nodes or edges includes reading their contents, which the in-process result does not: report the `contents` phase apart.
