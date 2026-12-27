#!/bin/bash
# If the installed service can't read a drive, shows which of its restrictions is in the way, and what the system
# refuses. For test systems only.
service=/usr/lib/ggbrowser/ggb-service
$service status | grep -q 'Failed$' || exit 0
options=/etc/systemd/system/ggbrowser.service.d
mkdir -p $options
for one in SystemCallFilter= CapabilityBoundingSet='~' NoNewPrivileges=no IPAddressDeny= \
    MemoryDenyWriteExecute=no; do
    printf '[Service]\n%s\n' "$one" > $options/try.conf
    systemctl daemon-reload
    systemctl reset-failed ggbrowser
    systemctl restart ggbrowser
    sleep 2
    echo "with $one: $($service status | tr '\n' ' ')"
done
rm -r $options
systemctl daemon-reload
systemctl stop ggbrowser
systemctl --version | head -1
uname -r
grep ' btrfs ' /proc/self/mountinfo
ls -lL /dev/mapper
timeout 5 strace -f -Z -o /tmp/calls $service run --data /tmp/lists --socket /tmp/ggb/socket
grep -v 'ENOENT\|EAGAIN\|resumed' /tmp/calls | tail -15
exit 0
