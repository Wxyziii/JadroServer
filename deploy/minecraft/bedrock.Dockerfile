ARG BASE_IMAGE
FROM ${BASE_IMAGE}
# The host administrator verifies and unpacks the official Linux distribution.
COPY bedrock/ /opt/bedrock/
COPY --chown=65532:65532 run-bedrock.sh /opt/minecraft/run-bedrock.sh
COPY run-with-console.sh /opt/minecraft/run-with-console.sh
RUN test -f /opt/bedrock/bedrock_server && chmod 0755 /opt/bedrock/bedrock_server \
    && mkdir /data \
    && cp /opt/bedrock/server.properties /opt/bedrock/allowlist.json /opt/bedrock/permissions.json /data/ \
    && for resource in behavior_packs resource_packs world_templates config definitions packetlimitconfig.json profanity_filter.wlist; do \
       if test -e "/opt/bedrock/$resource"; then ln -s "/opt/bedrock/$resource" "/data/$resource"; fi; \
       done \
    && chown -R 65532:65532 /data
USER 65532:65532
WORKDIR /data
EXPOSE 19132/udp
ENTRYPOINT ["/bin/sh", "/opt/minecraft/run-bedrock.sh"]
