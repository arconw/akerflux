# Discovery listing replay regression

Issue [#23](https://github.com/arconw/akerflux/issues/23) timed out when chat A replayed `sessions.import` with its consumed listing ID. `RUST_BACKTRACE=1` located that call in all three failures. The isolated test profiles used Unix socket paths under the 100-byte limit.

| Source | Targeted runs | Full discovery suite |
| --- | --- | --- |
| Clean `a365419` | 14 pass, 1 timeout (run 8) | 26 pass |
| Resumed candidate | 13 pass, 2 timeouts (runs 3 and 4) | 26 pass |
| Candidate with fixture correction | 20 pass | 26 pass |

The import opens a second ACP process for the same connector. The fixture used one shared command queue for both processes, so the second process could consume the replay intended for chat A. The fixture now binds the queue to chat A's working directory and imports a session in a descendant workspace. Publishing command files by rename also prevents the launcher from reading a partially written command. The replay still uses chat A's original listing ID and must return `conflict`.

The targeted command was `cargo test --locked --test discovery_reads_spec listing_ids_are_fenced_across_callers_and_replays -- --exact --test-threads=1`. Failed runs exited 101. Raw output and run statuses are under `.tmp/ghe-resume/discovery-{head,current,fixed}-*.log`. The fixed targeted repeats used the compiled test binary with the same test filter and thread count.
