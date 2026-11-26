# Devnet validator image with libfaketime, for the clock-skew fault (TODO 8.5.3, measurement plan
# §4.3). Build after the devnet image:
#   docker build -t miraset-chain:faketime -f scripts/devnet/faults/faketime.Dockerfile scripts/devnet/faults
FROM miraset-chain:devnet
USER root
RUN apt-get update \
    && apt-get install -y --no-install-recommends libfaketime \
    && rm -rf /var/lib/apt/lists/*
USER miraset
