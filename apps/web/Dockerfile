# syntax=docker/dockerfile:1

FROM node:22-bookworm-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb AS builder

WORKDIR /app

COPY apps/web/package.json apps/web/package-lock.json ./
RUN npm ci --no-audit --no-fund

COPY apps/web/ ./

ARG NEXT_PUBLIC_WORKER_PUBKEY_ED25519
ARG EXPECTED_WORKER_PUBKEY_ED25519
ARG KAGIDROP_ENV=production

ENV NEXT_PUBLIC_WORKER_PUBKEY_ED25519=${NEXT_PUBLIC_WORKER_PUBKEY_ED25519} \
    EXPECTED_WORKER_PUBKEY_ED25519=${EXPECTED_WORKER_PUBKEY_ED25519} \
    KAGIDROP_ENV=${KAGIDROP_ENV} \
    NEXT_TELEMETRY_DISABLED=1

RUN npm run build

FROM node:22-alpine@sha256:4e5e4d771c83a7427bf92fa7706b43a3bb0e0374ff2583319a4af2e46e05e694 AS runtime

WORKDIR /app

ENV NODE_ENV=production \
    HOSTNAME=0.0.0.0 \
    PORT=3000 \
    NEXT_TELEMETRY_DISABLED=1

COPY --chown=node:node --from=builder /app/.next/standalone ./

USER node

EXPOSE 3000
STOPSIGNAL SIGTERM

HEALTHCHECK --interval=10s --timeout=3s --retries=5 --start-period=15s \
    CMD node -e "fetch('http://127.0.0.1:3000/').then(r=>{if(!r.ok)process.exit(1)}).catch(()=>process.exit(1))"

CMD ["node", "server.js"]
