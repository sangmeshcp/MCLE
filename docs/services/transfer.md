# Transfer Family

Servers, service-managed users, their SSH keys and tags are kept and validated. No SFTP, FTP,
FTPS or AS2 endpoint listens: a server is reported `ONLINE` so that tools which wait for it go on,
but no file can be transferred. Host keys, managed workflows, connectors, AS2, accesses and web
apps are not served.
