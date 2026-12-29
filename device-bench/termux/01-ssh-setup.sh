#!/data/data/com.termux/files/usr/bin/bash
# Phase 1 (Termux side): install OpenSSH, authorize the laptop key, key-only login, start sshd.
# Run inside Termux:  bash /sdcard/Download/llm-setup/01-ssh-setup.sh
# Log: /sdcard/Download/llm-setup/01-ssh-setup.log (readable from the PC with adb)
D=/sdcard/Download/llm-setup
exec > >(tee "$D/01-ssh-setup.log") 2>&1
set -x
# Mandara_WIFI blocks outside DNS (8.8.8.8, Termux's default); its own resolver is 10.5.5.2.
# Keep public resolvers as fallbacks for other networks.
printf 'nameserver 10.5.5.2\nnameserver 8.8.8.8\nnameserver 1.1.1.1\noptions timeout:2 attempts:1\n' > $PREFIX/etc/resolv.conf
export DEBIAN_FRONTEND=noninteractive
APT_OPTS='-y -o Dpkg::Options::=--force-confnew'
# The phone gets no DNS answers on Mandara_WIFI: go through the laptop's pc-proxy.py when it is
# reachable (PROXY=http://<laptop-ip>:3128, default: 127.0.0.1:3128 via adb reverse or ssh -R).
PROXY=${PROXY:-http://127.0.0.1:3128}
if curl -s -m 5 -o /dev/null -x $PROXY http://packages-cf.termux.dev/; then
  export http_proxy=$PROXY https_proxy=$PROXY
  APT_OPTS="$APT_OPTS -o Acquire::http::Proxy=$http_proxy -o Acquire::https::Proxy=$https_proxy"
  echo "using laptop proxy"
fi
echo 'deb https://packages-cf.termux.dev/apt/termux-main stable main' > $PREFIX/etc/apt/sources.list
rm -f $PREFIX/etc/termux/chosen_mirrors
apt-get $APT_OPTS update 2>&1 | tee /dev/stderr | grep -qE '^(W|E): ' && exit 1
# no full upgrade: it would pull ~500 MB (clang/llvm are installed); openssh brings its own deps
apt-get $APT_OPTS install openssh || exit 1

mkdir -p ~/.ssh && chmod 700 ~/.ssh
touch ~/.ssh/authorized_keys
grep -qxF "$(cat $D/pc.pub)" ~/.ssh/authorized_keys || cat "$D/pc.pub" >> ~/.ssh/authorized_keys
chmod 600 ~/.ssh/authorized_keys

CFG=$PREFIX/etc/ssh/sshd_config
sed -i -E 's/^#?PasswordAuthentication .*/PasswordAuthentication no/' "$CFG"
grep -q '^PasswordAuthentication no' "$CFG" || echo 'PasswordAuthentication no' >> "$CFG"

pkill sshd; sshd
sleep 1
echo "USER=$(whoami)"
pgrep -a sshd
echo "DONE-01"
