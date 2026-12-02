#!/bin/sh
adduser -D -H azure 2>/dev/null
printf 'azurepw\nazurepw\n' | smbpasswd -a -s azure
exec smbd --foreground --no-process-group --debug-stdout
