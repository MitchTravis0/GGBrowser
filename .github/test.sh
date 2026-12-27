# Runs the tests and names the failed ones on the page of the build, where the log isn't needed to see them.
set -o pipefail
cargo test --locked --workspace --no-fail-fast "$@" 2>&1 | tee test.log && exit
{ grep -A 3 'panicked at' test.log; grep -E '^test .*FAILED$|^error' test.log; } | cut -c1-600 | head -60 |
    sed ':a;$!{N;ba};s/%/%25/g;s/\r//g;s/\n/%0A/g;s/^/::error::/'
exit 1
