# Image du serveur Relais.
#
#   docker build -f deploy/Dockerfile -t relais-server .
#   docker run --rm -v relais-data:/var/lib/relais relais-server init --public-address mon.domaine.fr:4433
#   docker run -d --name relaisd -p 4433:4433/udp -v relais-data:/var/lib/relais relais-server
#   docker exec relaisd relaisd pair

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p relais-server --bin relaisd

FROM debian:bookworm-slim
RUN useradd --system --home-dir /var/lib/relais --shell /usr/sbin/nologin relais \
    && mkdir -p /var/lib/relais && chown relais:relais /var/lib/relais
COPY --from=build /src/target/release/relaisd /usr/local/bin/relaisd
USER relais
ENV RELAIS_DATA_DIR=/var/lib/relais
# Mises à jour par une nouvelle image, pas par le serveur lui-même.
ENV RELAIS_DOCKER=1
VOLUME /var/lib/relais
EXPOSE 4433/udp
ENTRYPOINT ["relaisd"]
CMD ["run"]
