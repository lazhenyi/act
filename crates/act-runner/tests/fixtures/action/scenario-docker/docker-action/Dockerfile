FROM docker.io/library/alpine:3.20
COPY entrypoint.sh /entrypoint.sh
COPY post.sh /post.sh
RUN chmod +x /entrypoint.sh /post.sh
ENTRYPOINT ["/entrypoint.sh"]
