# The build context has the static binaries: amd64/cfbsidian and arm64/cfbsidian.
FROM --platform=$BUILDPLATFORM busybox:stable AS data
RUN mkdir /data

FROM scratch
ARG TARGETARCH
COPY --chmod=755 ${TARGETARCH}/cfbsidian /cfbsidian
COPY --from=data --chown=10001:10001 /data /data
ENV CFBSIDIAN_LISTEN=0.0.0.0:8080 CFBSIDIAN_DATA_DIR=/data CFBSIDIAN_CONFIG=/data/config.toml
USER 10001:10001
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/cfbsidian"]
CMD ["serve"]
