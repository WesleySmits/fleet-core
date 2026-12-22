#!/bin/sh
# Puts sshd on a Linux runner for the tests, which start it themselves. Its
# service stays off.
set -eu
if [ -x /usr/sbin/sshd ]; then
    echo "sshd is on this image"
    exit
fi
printf '#!/bin/sh\nexit 101\n' | sudo tee /usr/sbin/policy-rc.d >/dev/null
sudo chmod +x /usr/sbin/policy-rc.d
sudo apt-get install -qq -y openssh-server >/dev/null
