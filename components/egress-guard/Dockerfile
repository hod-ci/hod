# kiln/egress-guard's image: the guard (built by `just egress-guard-image`,
# a static musl binary) with nft and ip, which it runs.
FROM alpine:3.22
RUN apk add --no-cache nftables iproute2
COPY kiln-egress-guard /usr/local/bin/kiln-egress-guard
ENTRYPOINT ["/usr/local/bin/kiln-egress-guard"]
