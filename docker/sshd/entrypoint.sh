#!/bin/sh
set -eu

printf 'tunnelpw:%s\n' "$(cat /run/secrets/test_db_password)" | chpasswd
exec /usr/sbin/sshd -D -e
