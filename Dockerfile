# bootyard in a container. It needs the host's network (DHCP and PXE are
# broadcast on the LAN) and one capability:
#
#   docker run -d --name bootyard --network host --cap-drop ALL \
#     --cap-add NET_BIND_SERVICE \
#     -v /etc/bootyard:/etc/bootyard -v bootyard-state:/var/lib/bootyard \
#     -v /srv/isos:/srv/bootyard/iso:ro ghcr.io/dasunnimantha/bootyard
#
# The admin UI saves settings to /etc/bootyard/config.toml; mount it with
# :ro to make the settings read-only.
#
# Build from a static binary: docker build --build-arg BIN=./bootyard-static .
FROM scratch
ARG BIN=bootyard
COPY ${BIN} /usr/local/bin/bootyard
# Runs as root inside the container, but with every capability dropped except
# NET_BIND_SERVICE (see the run line above): a non-root user could not use it
# without file capabilities on the binary.
VOLUME ["/var/lib/bootyard"]
ENTRYPOINT ["/usr/local/bin/bootyard"]
CMD ["serve"]
