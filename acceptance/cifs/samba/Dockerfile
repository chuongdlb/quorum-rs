FROM alpine:3.20
RUN apk add --no-cache samba samba-common-tools cifs-utils
COPY smb.conf /etc/samba/smb.conf
COPY start.sh /start.sh
RUN chmod +x /start.sh && mkdir -p /share
EXPOSE 445
ENTRYPOINT ["/start.sh"]
