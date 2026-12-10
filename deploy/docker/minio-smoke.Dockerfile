# Disposable CI server only, not a deployment dependency. Build AGPL-3.0 source at an
# immutable commit rather than depend on availability of archived binaries/images.
FROM golang:1.24-alpine AS build
ADD https://codeload.github.com/minio/minio/tar.gz/f19c534b9f457773dcd043d977433e1a71525c3b /source.tar.gz
RUN mkdir /source && tar -xzf /source.tar.gz -C /source --strip-components=1
WORKDIR /source
RUN CGO_ENABLED=0 go build -trimpath -o /minio .

FROM scratch
COPY --from=build /minio /minio
COPY --from=build /source/LICENSE /LICENSE
USER 1000:1000
ENTRYPOINT ["/minio"]
CMD ["server", "/data", "--console-address", ":9001"]
