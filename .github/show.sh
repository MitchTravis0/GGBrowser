# Runs a command, and if it fails, shows its last lines on the page of the build.
set -o pipefail
"$@" 2>&1 | tee show.log && exit
tail -50 show.log | cut -c1-300 | sed ':a;$!{N;ba};s/%/%25/g;s/\r//g;s/\n/%0A/g;s/^/::error::/'
exit 1
