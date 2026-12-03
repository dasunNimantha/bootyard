# bootyard in a container. It needs the host's network (DHCP and PXE are
# broadcast on the LAN) and one capability:
#
#   docker run -d --name bootyard --network host --cap-drop ALL \
#     --cap-add NET_BIND_SERVICE \
#     -v /etc/bootyard:/etc/bootyard:ro -v bootyard-state:/var/lib/bootyard \
#     -v /srv/isos:/srv/bootyard/iso:ro ghcr.io/dasunnimantha/bootyard
#
# Build from a static binary: docker build --build-arg BIN=./bootyard-static .
FROM scratch
ARG BIN=bootyard
COPY ${BIN} /usr/local/bin/bootyard
USER 65532:65532
VOLUME ["/var/lib/bootyard"]
ENTRYPOINT ["/usr/local/bin/bootyard"]
CMD ["serve"]
