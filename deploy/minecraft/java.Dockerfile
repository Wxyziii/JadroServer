ARG BASE_IMAGE
FROM ${BASE_IMAGE}
COPY --chown=65532:65532 server.jar /opt/minecraft/server.jar
COPY --chown=65532:65532 run-java.sh /opt/minecraft/run-java.sh
COPY run-with-console.sh /opt/minecraft/run-with-console.sh
RUN mkdir /data && touch /data/.jadro-world && chown -R 65532:65532 /data
USER 65532:65532
WORKDIR /data
EXPOSE 25565/tcp
ENTRYPOINT ["/bin/sh", "/opt/minecraft/run-java.sh"]
