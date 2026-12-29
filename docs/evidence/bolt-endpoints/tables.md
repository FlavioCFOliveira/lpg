# Bolt endpoints: full tables

One table per comparison of [README.md](README.md). Each figure is the mean over 10 iterations of the per-process medians, with its coefficient of variation (cv). *p*: two-sided Student t; `–` where the framework does not test it (no variation). `µs` is the elapsed time, `KiB peak` the peak live heap above the start of the run. In the `Readers` rows, a run is the whole mix of reads.

## Short reads: tcp against tcp (A/A)
`20261225T020228Z-compare-reads-73A9A1DD9DA0A50B`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| category IS1 | µs | 167 (3.1 %) | 163 (1.1 %) | -2.0 % | 0.068 |
| category IS2 | µs | 800 (1.5 %) | 798 (1.1 %) | -0.3 % | 0.657 |
| category IS3 | µs | 296 (1.2 %) | 295 (1.5 %) | -0.3 % | 0.591 |
| category IS4 | µs | 154 (1.4 %) | 154 (1.7 %) | +0.3 % | 0.672 |
| category IS5 | µs | 158 (1.5 %) | 160 (2.9 %) | +1.0 % | 0.368 |
| category IS6 | µs | 184 (1.9 %) | 182 (1.8 %) | -1.0 % | 0.224 |
| category IS7 | µs | 470 (1.5 %) | 470 (1.5 %) | -0.1 % | 0.835 |
| Readers_16_Par | µs | 262 614 (2.0 %) | 262 162 (1.6 %) | -0.2 % | 0.831 |
| Readers_16_Par | records/s | 10 666 (2.0 %) | 10 683 (1.6 %) | +0.2 % | 0.846 |
| Readers_16_Par | µs CPU | 1 730 948 (1.4 %) | 1 731 500 (1.0 %) | +0.0 % | 0.953 |
| Readers_2_Par | µs | 574 597 (1.6 %) | 573 701 (0.8 %) | -0.2 % | 0.785 |
| Readers_2_Par | records/s | 4 874 (1.5 %) | 4 881 (0.8 %) | +0.1 % | 0.803 |
| Readers_2_Par | µs CPU | 1 361 718 (1.7 %) | 1 359 037 (0.7 %) | -0.2 % | 0.739 |
| Readers_4_Par | µs | 333 282 (1.3 %) | 335 590 (1.2 %) | +0.7 % | 0.243 |
| Readers_4_Par | records/s | 8 403 (1.3 %) | 8 345 (1.2 %) | -0.7 % | 0.240 |
| Readers_4_Par | µs CPU | 1 490 538 (1.2 %) | 1 494 937 (1.0 %) | +0.3 % | 0.555 |
| Readers_8_Par | µs | 241 824 (1.5 %) | 241 996 (1.5 %) | +0.1 % | 0.917 |
| Readers_8_Par | records/s | 11 581 (1.5 %) | 11 573 (1.5 %) | -0.1 % | 0.918 |
| Readers_8_Par | µs CPU | 1 667 528 (1.7 %) | 1 668 806 (1.2 %) | +0.1 % | 0.908 |
| Readers_Par | µs | 1 233 837 (1.3 %) | 1 227 307 (1.2 %) | -0.5 % | 0.360 |
| Readers_Par | records/s | 2 270 (1.3 %) | 2 282 (1.2 %) | +0.5 % | 0.361 |
| Readers_Par | µs CPU | 1 489 207 (1.4 %) | 1 480 558 (1.3 %) | -0.6 % | 0.348 |

## Short reads: in process against memory
`20261225T021003Z-compare-reads-D037EA430592D700`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| category IS1 | µs | 93.6 (3.0 %) | 128 (1.7 %) | +37.2 % | < 0.001 |
| category IS2 | µs | 629 (1.2 %) | 680 (0.8 %) | +8.1 % | < 0.001 |
| category IS3 | µs | 178 (1.5 %) | 216 (2.3 %) | +21.9 % | < 0.001 |
| category IS4 | µs | 82.9 (3.2 %) | 117 (1.4 %) | +41.1 % | < 0.001 |
| category IS5 | µs | 86.8 (2.1 %) | 122 (2.8 %) | +40.6 % | < 0.001 |
| category IS6 | µs | 111 (1.9 %) | 145 (1.3 %) | +31.4 % | < 0.001 |
| category IS7 | µs | 367 (1.9 %) | 415 (0.9 %) | +13.0 % | < 0.001 |
| One | µs | 928 464 (1.5 %) | 1 035 395 (1.6 %) | +11.5 % | < 0.001 |
| One | records/s | 3 016 (1.5 %) | 2 705 (1.6 %) | -10.3 % | < 0.001 |
| One | µs CPU | 952 449 (1.5 %) | 1 158 900 (1.5 %) | +21.7 % | < 0.001 |
| One | allocs | 1 436 300 (0.0 %) | 1 728 540 (0.0 %) | +20.3 % | – |
| One | KiB peak | 2 249 (0.1 %) | 2 257 (0.9 %) | +0.3 % | 0.234 |
| Readers_16_Par | µs | 232 365 (2.5 %) | 249 270 (1.8 %) | +7.3 % | < 0.001 |
| Readers_16_Par | records/s | 12 057 (2.5 %) | 11 236 (1.9 %) | -6.8 % | < 0.001 |
| Readers_16_Par | µs CPU | 1 121 242 (1.7 %) | 1 386 715 (1.5 %) | +23.7 % | < 0.001 |
| Readers_16_Par | allocs | 1 430 129 (1.8 %) | 1 721 656 (1.5 %) | +20.4 % | < 0.001 |
| Readers_16_Par | KiB peak | 4 014 (17.8 %) | 4 052 (14.2 %) | +1.0 % | 0.897 |
| Readers_2_Par | µs | 435 597 (2.1 %) | 494 949 (1.2 %) | +13.6 % | < 0.001 |
| Readers_2_Par | records/s | 6 431 (2.1 %) | 5 658 (1.2 %) | -12.0 % | < 0.001 |
| Readers_2_Par | µs CPU | 877 814 (2.1 %) | 1 081 749 (1.1 %) | +23.2 % | < 0.001 |
| Readers_2_Par | allocs | 1 434 302 (0.0 %) | 1 725 522 (0.0 %) | +20.3 % | < 0.001 |
| Readers_2_Par | KiB peak | 1 588 (0.7 %) | 1 618 (1.9 %) | +1.9 % | 0.010 |
| Readers_4_Par | µs | 258 321 (1.6 %) | 289 739 (0.6 %) | +12.2 % | < 0.001 |
| Readers_4_Par | records/s | 10 842 (1.6 %) | 9 664 (0.6 %) | -10.9 % | < 0.001 |
| Readers_4_Par | µs CPU | 972 338 (1.5 %) | 1 190 825 (0.5 %) | +22.5 % | < 0.001 |
| Readers_4_Par | allocs | 1 433 531 (0.0 %) | 1 725 158 (0.0 %) | +20.3 % | < 0.001 |
| Readers_4_Par | KiB peak | 2 822 (3.8 %) | 2 881 (1.9 %) | +2.1 % | 0.137 |
| Readers_8_Par | µs | 203 327 (0.9 %) | 218 526 (0.9 %) | +7.5 % | < 0.001 |
| Readers_8_Par | records/s | 13 772 (0.9 %) | 12 814 (0.9 %) | -7.0 % | < 0.001 |
| Readers_8_Par | µs CPU | 1 080 064 (1.7 %) | 1 324 660 (1.4 %) | +22.6 % | < 0.001 |
| Readers_8_Par | allocs | 1 429 487 (1.6 %) | 1 720 902 (1.4 %) | +20.4 % | < 0.001 |
| Readers_8_Par | KiB peak | 3 566 (8.9 %) | 3 896 (6.1 %) | +9.3 % | 0.017 |
| Readers_Par | µs | 971 098 (1.3 %) | 1 083 662 (1.2 %) | +11.6 % | < 0.001 |
| Readers_Par | records/s | 2 884 (1.3 %) | 2 584 (1.2 %) | -10.4 % | < 0.001 |
| Readers_Par | µs CPU | 995 124 (1.3 %) | 1 209 469 (1.1 %) | +21.5 % | < 0.001 |
| Readers_Par | allocs | 1 436 293 (0.0 %) | 1 728 541 (0.0 %) | +20.3 % | < 0.001 |
| Readers_Par | KiB peak | 836 (0.5 %) | 842 (0.1 %) | +0.7 % | < 0.001 |

## Short reads: in process against tcp
`20261225T021600Z-compare-reads-C4BB0CA4A38E7C33`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| category IS1 | µs | 94.0 (2.5 %) | 163 (1.2 %) | +73.8 % | < 0.001 |
| category IS2 | µs | 685 (0.9 %) | 777 (0.8 %) | +13.6 % | < 0.001 |
| category IS3 | µs | 174 (1.3 %) | 252 (1.6 %) | +44.9 % | < 0.001 |
| category IS4 | µs | 83.4 (3.5 %) | 155 (1.9 %) | +85.3 % | < 0.001 |
| category IS5 | µs | 87.6 (2.7 %) | 159 (2.2 %) | +81.1 % | < 0.001 |
| category IS6 | µs | 113 (1.2 %) | 185 (1.3 %) | +63.7 % | < 0.001 |
| category IS7 | µs | 417 (0.9 %) | 511 (1.2 %) | +22.5 % | < 0.001 |
| One | µs | 966 051 (1.6 %) | 1 161 722 (2.2 %) | +20.3 % | < 0.001 |
| One | records/s | 2 899 (1.6 %) | 2 411 (2.1 %) | -16.8 % | < 0.001 |
| One | µs CPU | 990 597 (1.7 %) | 1 408 239 (2.1 %) | +42.2 % | < 0.001 |
| One | allocs | 1 504 580 (0.0 %) | 1 796 600 (0.0 %) | +19.4 % | – |
| One | KiB peak | 2 673 (10.8 %) | 2 766 (0.1 %) | +3.5 % | 0.322 |
| Readers_16_Par | µs | 237 687 (1.8 %) | 258 138 (1.5 %) | +8.6 % | < 0.001 |
| Readers_16_Par | records/s | 11 784 (1.8 %) | 10 849 (1.5 %) | -7.9 % | < 0.001 |
| Readers_16_Par | µs CPU | 1 172 832 (2.4 %) | 1 707 644 (1.7 %) | +45.6 % | < 0.001 |
| Readers_16_Par | allocs | 1 493 082 (2.5 %) | 1 784 268 (2.1 %) | +19.5 % | < 0.001 |
| Readers_16_Par | KiB peak | 6 618 (27.2 %) | 6 497 (23.6 %) | -1.8 % | 0.873 |
| Readers_2_Par | µs | 452 639 (1.3 %) | 567 901 (1.2 %) | +25.5 % | < 0.001 |
| Readers_2_Par | records/s | 6 187 (1.3 %) | 4 931 (1.3 %) | -20.3 % | < 0.001 |
| Readers_2_Par | µs CPU | 911 016 (1.4 %) | 1 345 123 (1.1 %) | +47.7 % | < 0.001 |
| Readers_2_Par | allocs | 1 502 411 (0.0 %) | 1 793 782 (0.0 %) | +19.4 % | < 0.001 |
| Readers_2_Par | KiB peak | 2 535 (5.3 %) | 2 611 (1.8 %) | +3.0 % | 0.112 |
| Readers_4_Par | µs | 268 108 (0.9 %) | 330 018 (1.0 %) | +23.1 % | < 0.001 |
| Readers_4_Par | records/s | 10 444 (0.9 %) | 8 485 (1.0 %) | -18.8 % | < 0.001 |
| Readers_4_Par | µs CPU | 1 011 806 (0.9 %) | 1 475 662 (0.8 %) | +45.8 % | < 0.001 |
| Readers_4_Par | allocs | 1 501 946 (0.0 %) | 1 793 587 (0.0 %) | +19.4 % | < 0.001 |
| Readers_4_Par | KiB peak | 4 576 (7.5 %) | 4 677 (5.4 %) | +2.2 % | 0.462 |
| Readers_8_Par | µs | 207 143 (1.2 %) | 237 972 (1.7 %) | +14.9 % | < 0.001 |
| Readers_8_Par | records/s | 13 519 (1.2 %) | 11 769 (1.8 %) | -12.9 % | < 0.001 |
| Readers_8_Par | µs CPU | 1 128 132 (1.5 %) | 1 646 438 (1.0 %) | +45.9 % | < 0.001 |
| Readers_8_Par | allocs | 1 497 878 (1.5 %) | 1 789 695 (1.3 %) | +19.5 % | < 0.001 |
| Readers_8_Par | KiB peak | 5 719 (13.9 %) | 5 618 (10.2 %) | -1.8 % | 0.750 |
| Readers_Par | µs | 1 013 609 (1.8 %) | 1 222 237 (1.3 %) | +20.6 % | < 0.001 |
| Readers_Par | records/s | 2 763 (1.7 %) | 2 291 (1.3 %) | -17.1 % | < 0.001 |
| Readers_Par | µs CPU | 1 038 048 (1.8 %) | 1 474 244 (1.3 %) | +42.0 % | < 0.001 |
| Readers_Par | allocs | 1 504 581 (0.0 %) | 1 796 601 (0.0 %) | +19.4 % | – |
| Readers_Par | KiB peak | 1 351 (0.3 %) | 1 357 (0.1 %) | +0.4 % | < 0.001 |

## Large results: in process against memory
`20261225T023304Z-compare-results-27FD95506FE3D8DC`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| BoltQuery(Edges) | µs | 12 604 (0.6 %) | 58 631 (1.2 %) | +365.2 % | < 0.001 |
| BoltQuery(Edges) | µs CPU | 12 593 (0.6 %) | 63 092 (1.1 %) | +401.0 % | < 0.001 |
| BoltQuery(Edges) | allocs | 122 438 (0.0 %) | 630 252 (0.0 %) | +414.8 % | – |
| BoltQuery(Edges) | KiB peak | 804 (0.0 %) | 1 567 (0.0 %) | +95.0 % | – |
| BoltQuery(Messages) | µs | 89 804 (3.1 %) | 947 849 (1.6 %) | +955.5 % | < 0.001 |
| BoltQuery(Messages) | µs CPU | 89 512 (3.0 %) | 1 077 751 (1.4 %) | +1104.0 % | < 0.001 |
| BoltQuery(Messages) | allocs | 1 457 419 (0.0 %) | 13 877 199 (0.0 %) | +852.2 % | < 0.001 |
| BoltQuery(Messages) | KiB peak | 197 (0.0 %) | 1 594 (0.0 %) | +709.9 % | – |
| BoltQuery(Nodes) | µs | 544 (2.1 %) | 8 039 (2.0 %) | +1377.1 % | < 0.001 |
| BoltQuery(Nodes) | µs CPU | 555 (2.4 %) | 9 412 (1.6 %) | +1597.1 % | < 0.001 |
| BoltQuery(Nodes) | allocs | 7 919 (0.0 %) | 123 886 (0.0 %) | +1464.4 % | < 0.001 |
| BoltQuery(Nodes) | KiB peak | 171 (0.0 %) | 1 689 (0.0 %) | +888.4 % | – |
| BoltQuery(Scalars) | µs | 461 661 (3.1 %) | 517 411 (2.3 %) | +12.1 % | < 0.001 |
| BoltQuery(Scalars) | µs CPU | 458 124 (3.0 %) | 554 059 (2.2 %) | +20.9 % | < 0.001 |
| BoltQuery(Scalars) | allocs | 2 319 651 (0.0 %) | 2 611 052 (0.0 %) | +12.6 % | – |
| BoltQuery(Scalars) | KiB peak | 1 577 (0.0 %) | 1 553 (0.0 %) | -1.5 % | < 0.001 |
| BoltSlowRead(Messages) | µs | 2 095 998 (0.5 %) | 2 170 062 (0.4 %) | +3.5 % | < 0.001 |
| BoltSlowRead(Messages) | µs CPU | 308 224 (2.3 %) | 1 494 875 (0.8 %) | +385.0 % | < 0.001 |
| BoltSlowRead(Messages) | allocs | 1 457 419 (0.0 %) | 13 868 166 (0.0 %) | +851.6 % | < 0.001 |
| BoltSlowRead(Messages) | KiB peak | 197 (0.0 %) | 1 725 (0.1 %) | +777.3 % | < 0.001 |

## Large results: in process against tcp
`20261225T024210Z-compare-results-1527AF55D429D14E`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| BoltQuery(Edges) | µs | 12 686 (1.5 %) | 61 815 (1.7 %) | +387.3 % | < 0.001 |
| BoltQuery(Edges) | µs CPU | 12 681 (1.4 %) | 67 062 (1.7 %) | +428.9 % | < 0.001 |
| BoltQuery(Edges) | allocs | 122 438 (0.0 %) | 630 252 (0.0 %) | +414.8 % | – |
| BoltQuery(Edges) | KiB peak | 804 (0.0 %) | 1 567 (0.0 %) | +95.0 % | – |
| BoltQuery(Messages) | µs | 88 221 (3.0 %) | 982 964 (2.2 %) | +1014.2 % | < 0.001 |
| BoltQuery(Messages) | µs CPU | 87 991 (2.9 %) | 1 101 306 (1.8 %) | +1151.6 % | < 0.001 |
| BoltQuery(Messages) | allocs | 1 457 418 (0.0 %) | 13 877 202 (0.0 %) | +852.2 % | < 0.001 |
| BoltQuery(Messages) | KiB peak | 197 (0.0 %) | 1 586 (0.0 %) | +706.2 % | – |
| BoltQuery(Nodes) | µs | 540 (1.8 %) | 8 230 (2.5 %) | +1423.2 % | < 0.001 |
| BoltQuery(Nodes) | µs CPU | 552 (2.1 %) | 9 630 (1.8 %) | +1645.5 % | < 0.001 |
| BoltQuery(Nodes) | allocs | 7 919 (0.0 %) | 123 884 (0.0 %) | +1464.4 % | – |
| BoltQuery(Nodes) | KiB peak | 171 (0.0 %) | 1 689 (0.0 %) | +888.2 % | – |
| BoltQuery(Scalars) | µs | 464 536 (4.5 %) | 533 796 (1.5 %) | +14.9 % | < 0.001 |
| BoltQuery(Scalars) | µs CPU | 461 850 (4.3 %) | 576 033 (1.4 %) | +24.7 % | < 0.001 |
| BoltQuery(Scalars) | allocs | 2 319 651 (0.0 %) | 2 611 052 (0.0 %) | +12.6 % | – |
| BoltQuery(Scalars) | KiB peak | 1 577 (0.0 %) | 1 554 (0.0 %) | -1.5 % | – |
| BoltSlowRead(Messages) | µs | 2 091 054 (0.8 %) | 2 156 722 (0.5 %) | +3.1 % | < 0.001 |
| BoltSlowRead(Messages) | µs CPU | 305 785 (2.3 %) | 1 359 154 (3.0 %) | +344.5 % | < 0.001 |
| BoltSlowRead(Messages) | allocs | 1 457 419 (0.0 %) | 13 870 694 (0.0 %) | +851.7 % | < 0.001 |
| BoltSlowRead(Messages) | KiB peak | 197 (0.0 %) | 1 597 (0.1 %) | +711.9 % | < 0.001 |

## Large results: tcp against tcp (A/A)
`20261225T061315Z-compare-results-C318E5B3C1C4A731`, commit `050ab57`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| BoltQuery(Edges) | µs | 57 853 (2.9 %) | 58 668 (2.8 %) | +1.4 % | 0.287 |
| BoltQuery(Edges) | µs CPU | 63 334 (2.7 %) | 64 235 (2.5 %) | +1.4 % | 0.241 |
| BoltQuery(Edges) | allocs | 517 668 (0.0 %) | 517 668 (0.0 %) | +0.0 % | – |
| BoltQuery(Edges) | KiB peak | 1 397 (0.0 %) | 1 397 (0.0 %) | +0.0 % | – |
| BoltQuery(Messages) | µs | 727 302 (1.0 %) | 723 279 (1.8 %) | -0.6 % | 0.412 |
| BoltQuery(Messages) | µs CPU | 862 288 (1.0 %) | 856 955 (1.7 %) | -0.6 % | 0.322 |
| BoltQuery(Messages) | allocs | 8 971 664 (0.0 %) | 8 971 664 (0.0 %) | +0.0 % | – |
| BoltQuery(Messages) | KiB peak | 1 295 (0.0 %) | 1 295 (0.0 %) | +0.0 % | – |
| BoltQuery(Nodes) | µs | 7 355 (2.1 %) | 7 339 (1.1 %) | -0.2 % | 0.772 |
| BoltQuery(Nodes) | µs CPU | 7 856 (1.9 %) | 7 836 (0.9 %) | -0.3 % | 0.708 |
| BoltQuery(Nodes) | allocs | 87 200 (0.0 %) | 87 200 (0.0 %) | +0.0 % | – |
| BoltQuery(Nodes) | KiB peak | 1 688 (0.0 %) | 1 688 (0.0 %) | +0.0 % | – |
| BoltQuery(Scalars) | µs | 554 799 (3.9 %) | 552 095 (3.4 %) | -0.5 % | 0.769 |
| BoltQuery(Scalars) | µs CPU | 599 734 (3.7 %) | 597 250 (3.3 %) | -0.4 % | 0.796 |
| BoltQuery(Scalars) | allocs | 2 611 052 (0.0 %) | 2 611 052 (0.0 %) | +0.0 % | – |
| BoltQuery(Scalars) | KiB peak | 1 554 (0.0 %) | 1 554 (0.0 %) | +0.0 % | – |
| BoltSlowRead(Messages) | µs | 2 066 821 (0.3 %) | 2 070 848 (0.4 %) | +0.2 % | 0.213 |
| BoltSlowRead(Messages) | µs CPU | 1 016 623 (1.7 %) | 1 024 107 (1.3 %) | +0.7 % | 0.293 |
| BoltSlowRead(Messages) | allocs | 8 965 288 (0.0 %) | 8 965 237 (0.0 %) | -0.0 % | 0.249 |
| BoltSlowRead(Messages) | KiB peak | 1 304 (0.0 %) | 1 304 (0.0 %) | -0.0 % | 0.340 |

## Large results over memory: 17eea16 against 91d76b5
`20261225T060012Z-compare-results-3FA42E8DA1C7043A`, commit `17eea16`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| BoltQuery(Edges) | µs | 62 213 (3.4 %) | 56 895 (3.1 %) | -8.5 % | < 0.001 |
| BoltQuery(Edges) | µs CPU | 67 006 (3.4 %) | 61 782 (3.0 %) | -7.8 % | < 0.001 |
| BoltQuery(Edges) | allocs | 630 252 (0.0 %) | 517 668 (0.0 %) | -17.9 % | – |
| BoltQuery(Edges) | KiB peak | 1 567 (0.0 %) | 1 397 (0.0 %) | -10.9 % | – |
| BoltQuery(Messages) | µs | 958 643 (1.4 %) | 722 890 (2.3 %) | -24.6 % | < 0.001 |
| BoltQuery(Messages) | µs CPU | 1 094 030 (1.5 %) | 860 533 (3.0 %) | -21.3 % | < 0.001 |
| BoltQuery(Messages) | allocs | 13 877 199 (0.0 %) | 8 971 661 (0.0 %) | -35.3 % | – |
| BoltQuery(Messages) | KiB peak | 1 594 (0.0 %) | 1 303 (0.0 %) | -18.3 % | < 0.001 |
| BoltQuery(Nodes) | µs | 8 191 (1.9 %) | 7 280 (3.1 %) | -11.1 % | < 0.001 |
| BoltQuery(Nodes) | µs CPU | 9 588 (1.8 %) | 7 800 (2.8 %) | -18.7 % | < 0.001 |
| BoltQuery(Nodes) | allocs | 123 886 (0.0 %) | 87 202 (0.0 %) | -29.6 % | – |
| BoltQuery(Nodes) | KiB peak | 1 689 (0.0 %) | 1 688 (0.0 %) | -0.0 % | – |
| BoltQuery(Scalars) | µs | 525 903 (2.3 %) | 525 933 (2.6 %) | +0.0 % | 0.996 |
| BoltQuery(Scalars) | µs CPU | 563 625 (2.3 %) | 564 341 (2.6 %) | +0.1 % | 0.909 |
| BoltQuery(Scalars) | allocs | 2 611 052 (0.0 %) | 2 611 052 (0.0 %) | +0.0 % | – |
| BoltQuery(Scalars) | KiB peak | 1 553 (0.0 %) | 1 553 (0.0 %) | +0.0 % | – |
| BoltSlowRead(Messages) | µs | 2 052 010 (3.2 %) | 2 057 206 (2.9 %) | +0.3 % | 0.854 |
| BoltSlowRead(Messages) | µs CPU | 1 242 797 (10.4 %) | 1 070 196 (10.3 %) | -13.9 % | 0.005 |
| BoltSlowRead(Messages) | allocs | 13 868 153 (0.0 %) | 8 962 625 (0.0 %) | -35.4 % | < 0.001 |
| BoltSlowRead(Messages) | KiB peak | 1 724 (0.0 %) | 1 431 (0.0 %) | -17.0 % | < 0.001 |

## Writes: tcp against tcp (A/A)
`20261225T025119Z-compare-writes-F51B0BC9CB07EC4C`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| category IU1 | µs | 4 636 (11.8 %) | 6 350 (45.8 %) | +37.0 % | 0.084 |
| category IU1 | records/s | 218 (11.2 %) | 178 (28.8 %) | -18.3 % | 0.039 |
| category IU2 | µs | 1 532 (6.6 %) | 1 582 (4.9 %) | +3.3 % | 0.229 |
| category IU2 | records/s | 656 (6.8 %) | 634 (5.3 %) | -3.4 % | 0.227 |
| category IU3 | µs | 1 544 (6.5 %) | 1 596 (4.9 %) | +3.4 % | 0.208 |
| category IU3 | records/s | 650 (6.7 %) | 628 (5.1 %) | -3.5 % | 0.205 |
| category IU4 | µs | 2 095 (9.7 %) | 2 158 (7.1 %) | +3.0 % | 0.448 |
| category IU4 | records/s | 481 (10.0 %) | 466 (7.4 %) | -3.3 % | 0.411 |
| category IU5 | µs | 1 541 (6.8 %) | 1 592 (5.0 %) | +3.3 % | 0.241 |
| category IU5 | records/s | 652 (6.9 %) | 630 (5.3 %) | -3.3 % | 0.238 |
| category IU6 | µs | 2 004 (7.4 %) | 2 079 (5.4 %) | +3.8 % | 0.220 |
| category IU6 | records/s | 502 (7.5 %) | 482 (5.8 %) | -3.8 % | 0.213 |
| category IU7 | µs | 2 201 (8.3 %) | 2 266 (6.6 %) | +3.0 % | 0.397 |
| category IU7 | records/s | 457 (8.6 %) | 443 (7.1 %) | -3.1 % | 0.387 |
| category IU8 | µs | 1 689 (7.5 %) | 1 752 (5.9 %) | +3.8 % | 0.233 |
| category IU8 | records/s | 595 (7.8 %) | 572 (6.1 %) | -3.8 % | 0.230 |
| category Notes | µs | 6 144 (5.7 %) | 6 485 (9.4 %) | +5.6 % | 0.141 |
| category Notes | records/s | 489 614 (5.2 %) | 466 034 (8.8 %) | -4.8 % | 0.138 |
| BoltInsert | µs | 1 219 (3.8 %) | 1 208 (4.1 %) | -1.0 % | 0.597 |
| BoltInsert | records/s | 821 (4.0 %) | 829 (4.3 %) | +1.0 % | 0.605 |
| BoltUpdate IU1 | µs | 4 636 (11.8 %) | 6 350 (45.8 %) | +37.0 % | 0.084 |
| BoltUpdate IU1 | records/s | 218 (11.2 %) | 178 (28.8 %) | -18.3 % | 0.039 |
| BoltUpdate IU2 | µs | 1 532 (6.6 %) | 1 582 (4.9 %) | +3.3 % | 0.229 |
| BoltUpdate IU2 | records/s | 656 (6.8 %) | 634 (5.3 %) | -3.4 % | 0.227 |
| BoltUpdate IU3 | µs | 1 544 (6.5 %) | 1 596 (4.9 %) | +3.4 % | 0.208 |
| BoltUpdate IU3 | records/s | 650 (6.7 %) | 628 (5.1 %) | -3.5 % | 0.205 |
| BoltUpdate IU4 | µs | 2 095 (9.7 %) | 2 158 (7.1 %) | +3.0 % | 0.448 |
| BoltUpdate IU4 | records/s | 481 (10.0 %) | 466 (7.4 %) | -3.3 % | 0.411 |
| BoltUpdate IU5 | µs | 1 541 (6.8 %) | 1 592 (5.0 %) | +3.3 % | 0.241 |
| BoltUpdate IU5 | records/s | 652 (6.9 %) | 630 (5.3 %) | -3.3 % | 0.238 |
| BoltUpdate IU6 | µs | 2 004 (7.4 %) | 2 079 (5.4 %) | +3.8 % | 0.220 |
| BoltUpdate IU6 | records/s | 502 (7.5 %) | 482 (5.8 %) | -3.8 % | 0.213 |
| BoltUpdate IU7 | µs | 2 201 (8.3 %) | 2 266 (6.6 %) | +3.0 % | 0.397 |
| BoltUpdate IU7 | records/s | 457 (8.6 %) | 443 (7.1 %) | -3.1 % | 0.387 |
| BoltUpdate IU8 | µs | 1 689 (7.5 %) | 1 752 (5.9 %) | +3.8 % | 0.233 |
| BoltUpdate IU8 | records/s | 595 (7.8 %) | 572 (6.1 %) | -3.8 % | 0.230 |

## Writes: in process against memory
`20261225T030343Z-compare-writes-7BE3AA5C394421D3`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| BoltInsert | µs | 1 089 (0.8 %) | 1 173 (0.5 %) | +7.7 % | < 0.001 |
| BoltInsert | records/s | 918 (0.8 %) | 852 (0.5 %) | -7.2 % | < 0.001 |
| BoltInsert | µs CPU | 297 (3.7 %) | 430 (2.1 %) | +44.7 % | – |
| BoltInsert | allocs | 292 (2.1 %) | 396 (0.0 %) | +35.6 % | < 0.001 |
| BoltInsert | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU1 | µs | 4 092 (7.0 %) | 5 017 (28.2 %) | +22.6 % | 0.058 |
| BoltUpdate IU1 | records/s | 246 (7.9 %) | 209 (18.5 %) | -15.0 % | 0.015 |
| BoltUpdate IU1 | µs CPU | 2 496 (12.0 %) | 3 490 (16.7 %) | +39.8 % | < 0.001 |
| BoltUpdate IU1 | allocs | 4 595 (0.2 %) | 5 508 (0.0 %) | +19.9 % | < 0.001 |
| BoltUpdate IU1 | syncs | 2.00 (0.0 %) | 2.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU2 | µs | 1 361 (2.4 %) | 1 495 (0.9 %) | +9.8 % | < 0.001 |
| BoltUpdate IU2 | records/s | 735 (2.4 %) | 669 (0.9 %) | -9.0 % | < 0.001 |
| BoltUpdate IU2 | µs CPU | 543 (6.5 %) | 731 (1.8 %) | +34.5 % | < 0.001 |
| BoltUpdate IU2 | allocs | 554 (1.2 %) | 674 (0.1 %) | +21.8 % | < 0.001 |
| BoltUpdate IU2 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU3 | µs | 1 373 (2.6 %) | 1 506 (1.0 %) | +9.7 % | < 0.001 |
| BoltUpdate IU3 | records/s | 729 (2.7 %) | 664 (1.0 %) | -8.9 % | < 0.001 |
| BoltUpdate IU3 | µs CPU | 558 (7.4 %) | 744 (2.1 %) | +33.5 % | < 0.001 |
| BoltUpdate IU3 | allocs | 555 (1.3 %) | 677 (0.1 %) | +21.9 % | < 0.001 |
| BoltUpdate IU3 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU4 | µs | 1 850 (4.7 %) | 2 058 (2.5 %) | +11.3 % | < 0.001 |
| BoltUpdate IU4 | records/s | 542 (4.9 %) | 486 (2.5 %) | -10.3 % | < 0.001 |
| BoltUpdate IU4 | µs CPU | 1 037 (8.4 %) | 1 350 (2.8 %) | +30.2 % | < 0.001 |
| BoltUpdate IU4 | allocs | 970 (0.7 %) | 1 189 (0.1 %) | +22.6 % | < 0.001 |
| BoltUpdate IU4 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU5 | µs | 1 373 (2.6 %) | 1 499 (0.8 %) | +9.1 % | < 0.001 |
| BoltUpdate IU5 | records/s | 729 (2.7 %) | 667 (0.8 %) | -8.4 % | < 0.001 |
| BoltUpdate IU5 | µs CPU | 563 (6.8 %) | 742 (1.8 %) | +31.7 % | < 0.001 |
| BoltUpdate IU5 | allocs | 554 (1.3 %) | 676 (0.0 %) | +21.9 % | < 0.001 |
| BoltUpdate IU5 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU6 | µs | 1 936 (4.1 %) | 2 016 (1.6 %) | +4.1 % | 0.008 |
| BoltUpdate IU6 | records/s | 518 (4.5 %) | 496 (1.6 %) | -4.1 % | 0.013 |
| BoltUpdate IU6 | µs CPU | 1 141 (7.1 %) | 1 273 (2.3 %) | +11.6 % | < 0.001 |
| BoltUpdate IU6 | allocs | 956 (0.6 %) | 1 094 (0.0 %) | +14.5 % | < 0.001 |
| BoltUpdate IU6 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU7 | µs | 2 083 (4.1 %) | 2 221 (1.4 %) | +6.6 % | < 0.001 |
| BoltUpdate IU7 | records/s | 481 (4.4 %) | 450 (1.4 %) | -6.3 % | < 0.001 |
| BoltUpdate IU7 | µs CPU | 1 276 (6.8 %) | 1 470 (2.1 %) | +15.2 % | < 0.001 |
| BoltUpdate IU7 | allocs | 941 (0.4 %) | 1 075 (0.1 %) | +14.3 % | < 0.001 |
| BoltUpdate IU7 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU8 | µs | 1 538 (2.7 %) | 1 665 (1.6 %) | +8.2 % | < 0.001 |
| BoltUpdate IU8 | records/s | 651 (2.7 %) | 601 (1.6 %) | -7.7 % | < 0.001 |
| BoltUpdate IU8 | µs CPU | 734 (6.3 %) | 913 (2.7 %) | +24.4 % | < 0.001 |
| BoltUpdate IU8 | allocs | 621 (1.4 %) | 743 (0.0 %) | +19.7 % | < 0.001 |
| BoltUpdate IU8 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |

## Writes: in process against tcp
`20261225T031627Z-compare-writes-42A15054718B9480`, commit `379c209`, 10 iterations

| Task | Metric | Baseline (cv) | Candidate (cv) | Difference | *p* |
|---|---|---|---|---|---|
| BoltInsert | µs | 1 089 (0.9 %) | 1 248 (0.9 %) | +14.7 % | < 0.001 |
| BoltInsert | records/s | 919 (0.9 %) | 801 (0.9 %) | -12.8 % | < 0.001 |
| BoltInsert | µs CPU | 296 (3.7 %) | 539 (2.5 %) | +82.0 % | – |
| BoltInsert | allocs | 294 (0.0 %) | 396 (0.0 %) | +34.7 % | – |
| BoltInsert | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU1 | µs | 4 052 (5.4 %) | 5 874 (40.4 %) | +45.0 % | 0.026 |
| BoltUpdate IU1 | records/s | 247 (5.9 %) | 184 (21.5 %) | -25.6 % | < 0.001 |
| BoltUpdate IU1 | µs CPU | 2 456 (10.1 %) | 4 555 (16.4 %) | +85.4 % | < 0.001 |
| BoltUpdate IU1 | allocs | 4 584 (0.2 %) | 5 508 (0.0 %) | +20.2 % | < 0.001 |
| BoltUpdate IU1 | syncs | 2.00 (0.0 %) | 2.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU2 | µs | 1 364 (2.4 %) | 1 629 (1.0 %) | +19.5 % | < 0.001 |
| BoltUpdate IU2 | records/s | 734 (2.5 %) | 614 (1.0 %) | -16.3 % | < 0.001 |
| BoltUpdate IU2 | µs CPU | 550 (6.5 %) | 865 (1.5 %) | +57.4 % | < 0.001 |
| BoltUpdate IU2 | allocs | 552 (1.3 %) | 675 (0.0 %) | +22.2 % | < 0.001 |
| BoltUpdate IU2 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU3 | µs | 1 384 (2.0 %) | 1 642 (1.0 %) | +18.7 % | < 0.001 |
| BoltUpdate IU3 | records/s | 723 (2.0 %) | 609 (1.0 %) | -15.8 % | < 0.001 |
| BoltUpdate IU3 | µs CPU | 569 (5.0 %) | 881 (1.9 %) | +54.8 % | < 0.001 |
| BoltUpdate IU3 | allocs | 554 (1.3 %) | 678 (0.0 %) | +22.3 % | < 0.001 |
| BoltUpdate IU3 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU4 | µs | 1 872 (4.4 %) | 2 239 (1.8 %) | +19.6 % | < 0.001 |
| BoltUpdate IU4 | records/s | 535 (4.8 %) | 447 (1.8 %) | -16.5 % | < 0.001 |
| BoltUpdate IU4 | µs CPU | 1 046 (7.2 %) | 1 606 (2.9 %) | +53.5 % | < 0.001 |
| BoltUpdate IU4 | allocs | 967 (0.6 %) | 1 190 (0.0 %) | +23.0 % | < 0.001 |
| BoltUpdate IU4 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU5 | µs | 1 376 (2.2 %) | 1 642 (0.8 %) | +19.3 % | < 0.001 |
| BoltUpdate IU5 | records/s | 727 (2.3 %) | 609 (0.8 %) | -16.2 % | < 0.001 |
| BoltUpdate IU5 | µs CPU | 568 (5.9 %) | 884 (1.2 %) | +55.5 % | < 0.001 |
| BoltUpdate IU5 | allocs | 553 (1.4 %) | 676 (0.0 %) | +22.2 % | < 0.001 |
| BoltUpdate IU5 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU6 | µs | 1 924 (6.2 %) | 2 155 (3.3 %) | +12.0 % | < 0.001 |
| BoltUpdate IU6 | records/s | 522 (7.1 %) | 465 (3.5 %) | -11.0 % | < 0.001 |
| BoltUpdate IU6 | µs CPU | 1 132 (10.6 %) | 1 410 (5.5 %) | +24.5 % | < 0.001 |
| BoltUpdate IU6 | allocs | 953 (0.7 %) | 1 094 (0.0 %) | +14.8 % | < 0.001 |
| BoltUpdate IU6 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU7 | µs | 2 097 (3.1 %) | 2 361 (0.8 %) | +12.6 % | < 0.001 |
| BoltUpdate IU7 | records/s | 477 (3.2 %) | 424 (0.9 %) | -11.2 % | < 0.001 |
| BoltUpdate IU7 | µs CPU | 1 288 (5.1 %) | 1 622 (1.4 %) | +25.9 % | < 0.001 |
| BoltUpdate IU7 | allocs | 940 (0.4 %) | 1 076 (0.0 %) | +14.5 % | < 0.001 |
| BoltUpdate IU7 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |
| BoltUpdate IU8 | µs | 1 537 (4.0 %) | 1 835 (2.5 %) | +19.4 % | < 0.001 |
| BoltUpdate IU8 | records/s | 652 (4.2 %) | 545 (2.6 %) | -16.4 % | < 0.001 |
| BoltUpdate IU8 | µs CPU | 725 (8.8 %) | 1 084 (3.8 %) | +49.4 % | < 0.001 |
| BoltUpdate IU8 | allocs | 620 (1.3 %) | 743 (0.0 %) | +19.9 % | < 0.001 |
| BoltUpdate IU8 | syncs | 1.00 (0.0 %) | 1.00 (0.0 %) | +0.0 % | – |

## Wire layer

`bench.sh run algs/micro/bolt.alg` at `379c209`, 20 runs of each operation. The `kind` names the value encoded or decoded; `bytes` the length of the message. The operations `connect` and `exchange` run a client and a server of the crate over an in-memory stream.

| Operation | Time per operation | cv |
|---|---|---|
| `encode kind:null` | 6.1 ns | 4.26 % |
| `encode kind:bool` | 6.3 ns | 6.22 % |
| `encode kind:int` | 7.4 ns | 3.92 % |
| `encode kind:float` | 6.8 ns | 5.81 % |
| `encode kind:string` | 11.3 ns | 20.72 % |
| `encode kind:bytes` | 10.4 ns | 5.63 % |
| `encode kind:list` | 112.5 ns | 0.91 % |
| `encode kind:map` | 37.7 ns | 0.89 % |
| `encode kind:date` | 10.4 ns | 0.50 % |
| `encode kind:local_time` | 8.9 ns | 2.06 % |
| `encode kind:zoned_time` | 12.1 ns | 1.97 % |
| `encode kind:local_datetime` | 14.0 ns | 1.44 % |
| `encode kind:zoned_datetime` | 15.5 ns | 1.05 % |
| `encode kind:duration` | 13.7 ns | 1.88 % |
| `encode kind:point` | 13.4 ns | 1.08 % |
| `encode kind:node` | 77.5 ns | 4.33 % |
| `encode kind:edge` | 99.8 ns | 1.60 % |
| `encode kind:path` | 392.0 ns | 0.49 % |
| `decode kind:null` | 26.4 ns | 1.05 % |
| `decode kind:bool` | 26.4 ns | 1.08 % |
| `decode kind:int` | 27.0 ns | 1.06 % |
| `decode kind:float` | 31.6 ns | 1.14 % |
| `decode kind:string` | 57.0 ns | 0.41 % |
| `decode kind:bytes` | 49.9 ns | 0.26 % |
| `decode kind:list` | 418.2 ns | 0.23 % |
| `decode kind:map` | 222.4 ns | 2.80 % |
| `decode kind:date` | 41.6 ns | 0.15 % |
| `decode kind:local_time` | 38.5 ns | 1.38 % |
| `decode kind:zoned_time` | 39.6 ns | 0.24 % |
| `decode kind:local_datetime` | 54.3 ns | 0.31 % |
| `decode kind:zoned_datetime` | 70.3 ns | 0.25 % |
| `decode kind:duration` | 61.2 ns | 0.54 % |
| `decode kind:point` | 77.8 ns | 1.34 % |
| `decode kind:node` | 274.3 ns | 0.54 % |
| `decode kind:edge` | 260.8 ns | 0.84 % |
| `decode kind:path` | 810.8 ns | 0.22 % |
| `frame bytes:100` | 8.1 ns | 0.79 % |
| `dechunk bytes:100` | 13.4 ns | 0.46 % |
| `frame bytes:8192` | 68.6 ns | 0.35 % |
| `dechunk bytes:8192` | 74.2 ns | 0.57 % |
| `frame bytes:1048576` | 19.9 µs | 0.91 % |
| `dechunk bytes:1048576` | 21.6 µs | 0.93 % |
| `handshake` | 192.5 ns | 1.30 % |
| `connect` | 50.7 µs | 4.47 % |
| `exchange request:reset` | 10.4 µs | 8.65 % |
| `exchange request:run` | 54.0 µs | 4.42 % |
