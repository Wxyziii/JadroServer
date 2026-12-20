ARG BASE_IMAGE
FROM ${BASE_IMAGE}
# The host administrator verifies and unpacks the official Linux distribution.
COPY bedrock/ /opt/bedrock/
COPY --chown=65532:65532 run-bedrock.sh /opt/minecraft/run-bedrock.sh
RUN test -f /opt/bedrock/bedrock_server && chmod 0755 /opt/bedrock/bedrock_server \
    && mkdir /data \
    && cp /opt/bedrock/server.properties /opt/bedrock/allowlist.json /opt/bedrock/permissions.json /data/ \
    && ln -s /opt/bedrock/behavior_packs /opt/bedrock/resource_packs /opt/bedrock/world_templates /opt/bedrock/config /data/ \
    && chown -R 65532:65532 /data
USER 65532:65532
WORKDIR /data
EXPOSE 19132/udp
ENTRYPOINT ["/bin/sh", "/opt/minecraft/run-bedrock.sh"]
