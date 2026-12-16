import crypto from "node:crypto";
import { expect, type Page } from "@playwright/test";
import * as ed from "@noble/ed25519";
import { sha512 } from "@noble/hashes/sha2.js";
import canonicalize from "canonicalize";
import type {
  AttestationManifest,
  CreateDropResponseDto,
  DemoDropItemDto,
  DropStatus,
  PublicConfigDto,
  PublicDropMetadataDto,
  TelemetrySnapshotDto,
  ZipEntryMeta,
} from "../../src/lib/api-client.ts";

ed.hashes.sha512 = sha512;

export const DEV_WORKER_PRIVKEY_HEX =
  "0101010101010101010101010101010101010101010101010101010101010101";
export const DEV_WORKER_PUBKEY_HEX =
  "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";

export const DEFAULT_PUBLIC_CONFIG: PublicConfigDto = {
  max_upload_bytes: 262_144_000,
  rebalancer_mode: "auto",
  can_reissue_enabled: false,
  network_currency: "Fibt",
};

// Minimal valid 1x1 RGBA PNG.
export const SAMPLE_PNG_BYTES = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=",
  "base64"
);

// Minimal valid ZIP (empty archive end-of-central-directory).
export const SAMPLE_ZIP_BYTES = Buffer.from(
  "504b0506000000000000000000000000000000000000",
  "hex"
);

export const SAMPLE_SALT_B64URL = "k9P2mV8xQ4rT7nB1wZ5cAA";
export const SAMPLE_SELLER_TOKEN = "st_e2e_seller_token_0123456789abcdef";

export function computeAdditivePricing(netBase: bigint): {
  net: string;
  fee: string;
  total: string;
} {
  const fee = (netBase * 15_000n + 999_999n) / 1_000_000n;
  return {
    net: netBase.toString(),
    fee: fee.toString(),
    total: (netBase + fee).toString(),
  };
}

export function sha256Hex(bytes: Uint8Array): string {
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

export function decodeBase64Url(input: string): Buffer {
  const normalized = input.replace(/-/g, "+").replace(/_/g, "/");
  const padLen = (4 - (normalized.length % 4)) % 4;
  return Buffer.from(normalized + "=".repeat(padLen), "base64");
}

export function encryptDropPayload(
  plaintext: Buffer,
  preimageHex: string,
  saltB64url: string
): { ciphertext: Buffer; paymentHashHex: string } {
  const ikm = Buffer.from(preimageHex, "hex");
  const salt = decodeBase64Url(saltB64url);
  const key = crypto.hkdfSync(
    "sha256",
    ikm,
    salt,
    Buffer.from("kagidrop-aes-256-gcm-v1", "utf8"),
    32
  );
  const nonce = Buffer.from("333333333333333333333333", "hex");
  const cipher = crypto.createCipheriv("aes-256-gcm", Buffer.from(key), nonce);
  const enc = Buffer.concat([cipher.update(plaintext), cipher.final()]);
  const tag = cipher.getAuthTag();
  return {
    ciphertext: Buffer.concat([nonce, enc, tag]),
    paymentHashHex: sha256Hex(ikm),
  };
}

export async function signManifestFixture(params: {
  drop_id: string;
  file_type: "png" | "jpeg" | "webp" | "zip";
  filename: string;
  plaintext: Buffer;
  plaintextSizeOverride?: number;
  ciphertext: Buffer;
  previewBytes?: Buffer;
  payment_hash: string;
  udt_amount: string;
  expiry_unix: number;
  zip_entries?: ZipEntryMeta[];
  privKeyHex?: string;
}): Promise<AttestationManifest> {
  const privBytes = Buffer.from(
    params.privKeyHex ?? DEV_WORKER_PRIVKEY_HEX,
    "hex"
  );
  const pubBytes = await ed.getPublicKeyAsync(privBytes);
  const pubHex = Buffer.from(pubBytes).toString("hex");

  const entries = params.zip_entries ?? [];
  const unsigned = {
    version: "1.0",
    drop_id: params.drop_id,
    file_type: params.file_type,
    filename: params.filename,
    plaintext_size_bytes:
      params.plaintextSizeOverride ?? params.plaintext.byteLength,
    plaintext_sha256: sha256Hex(params.plaintext),
    ciphertext_sha256: sha256Hex(params.ciphertext),
    preview_sha256: sha256Hex(params.previewBytes ?? SAMPLE_PNG_BYTES),
    payment_hash: params.payment_hash,
    hash_algorithm: "sha256",
    udt_amount: params.udt_amount,
    expiry_unix: params.expiry_unix,
    zip_entries_count: entries.length,
    zip_entries: entries,
    worker_pubkey_ed25519: pubHex,
  };

  const canonical = canonicalize(unsigned);
  if (typeof canonical !== "string") {
    throw new Error("Failed to canonicalize fixture manifest");
  }
  const sigBytes = await ed.signAsync(
    Buffer.from(canonical, "utf8"),
    privBytes
  );

  return {
    ...unsigned,
    worker_signature: Buffer.from(sigBytes).toString("hex"),
  };
}

export interface SignedDropFixture {
  dropId: string;
  saltB64url: string;
  preimageHex: string;
  plaintext: Buffer;
  ciphertext: Buffer;
  previewBytes: Buffer;
  metadata: PublicDropMetadataDto;
  createResponse: CreateDropResponseDto;
  sellerSessionRecord: {
    drop_id: string;
    hold_invoice: string;
    seller_token: string;
    salt_b64url: string;
    expires_at: number;
    status: DropStatus;
    net_udt_base: string;
    fee_base: string;
    buyer_total_base: string;
    manifest: AttestationManifest;
  };
}

export async function buildSignedDropFixture(options?: {
  dropId?: string;
  fileType?: "png" | "jpeg" | "webp" | "zip";
  filename?: string;
  plaintext?: Buffer;
  plaintextSizeOverride?: number;
  netUdtBase?: bigint;
  status?: DropStatus;
  canReissue?: boolean;
  isDemo?: boolean;
  expiresAt?: number;
  zipEntries?: ZipEntryMeta[];
  preimageHex?: string;
  saltB64url?: string;
  tamperSignature?: boolean;
  privKeyHex?: string;
}): Promise<SignedDropFixture> {
  const dropId = options?.dropId ?? "kd_01JFKAGIDROP55E2ETEST00001";
  const fileType = options?.fileType ?? "png";
  const filename =
    options?.filename ??
    (fileType === "zip" ? "release-bundle.zip" : "watermarked-render.png");
  const plaintext =
    options?.plaintext ??
    (fileType === "zip" ? SAMPLE_ZIP_BYTES : SAMPLE_PNG_BYTES);
  const previewBytes = SAMPLE_PNG_BYTES;
  const preimageHex = options?.preimageHex ?? "44".repeat(32);
  const saltB64url = options?.saltB64url ?? SAMPLE_SALT_B64URL;
  const { ciphertext, paymentHashHex } = encryptDropPayload(
    plaintext,
    preimageHex,
    saltB64url
  );
  const pricing = computeAdditivePricing(options?.netUdtBase ?? 150_000_000n);
  const expiresAt =
    options?.expiresAt ?? Math.floor(Date.now() / 1000) + 86_400;
  const status = options?.status ?? "Pending";

  const manifest = await signManifestFixture({
    drop_id: dropId,
    file_type: fileType,
    filename,
    plaintext,
    plaintextSizeOverride: options?.plaintextSizeOverride,
    ciphertext,
    previewBytes,
    payment_hash: paymentHashHex,
    udt_amount: pricing.net,
    expiry_unix: expiresAt,
    zip_entries:
      options?.zipEntries ??
      (fileType === "zip"
        ? [
            {
              path: "assets/hero.png",
              size_bytes: 1_024,
              sha256: "aa".repeat(32),
            },
            {
              path: "docs/readme.txt",
              size_bytes: 512,
              sha256: "bb".repeat(32),
            },
          ]
        : []),
    privKeyHex: options?.privKeyHex,
  });

  if (options?.tamperSignature) {
    manifest.worker_signature = "00".repeat(64);
  }

  const holdInvoice = `fibt1hold_${dropId.toLowerCase()}`;
  const metadata: PublicDropMetadataDto = {
    drop_id: dropId,
    status,
    is_demo: options?.isDemo ?? false,
    hold_invoice: holdInvoice,
    preview_url: `/api/drops/${dropId}/preview`,
    ciphertext_url: `/api/drops/${dropId}/ciphertext`,
    net_udt_base: pricing.net,
    fee_base: pricing.fee,
    buyer_total_base: pricing.total,
    expires_at: expiresAt,
    can_reissue: options?.canReissue ?? false,
    settled_preimage_hex: status === "Settled" ? preimageHex : null,
    manifest,
  };

  const createResponse: CreateDropResponseDto = {
    drop_id: dropId,
    hold_invoice: holdInvoice,
    seller_token: SAMPLE_SELLER_TOKEN,
    salt_b64url: saltB64url,
    expires_at: expiresAt,
    manifest,
  };

  const sellerSessionRecord = {
    drop_id: dropId,
    hold_invoice: holdInvoice,
    seller_token: SAMPLE_SELLER_TOKEN,
    salt_b64url: saltB64url,
    expires_at: expiresAt,
    status,
    net_udt_base: pricing.net,
    fee_base: pricing.fee,
    buyer_total_base: pricing.total,
    manifest,
  };

  return {
    dropId,
    saltB64url,
    preimageHex,
    plaintext,
    ciphertext,
    previewBytes,
    metadata,
    createResponse,
    sellerSessionRecord,
  };
}

export function buildDemoDropItems(): DemoDropItemDto[] {
  return [
    {
      drop_id: "kd_01JFKAGIDROPDEMOPNG000001",
      filename: "bali-villa-archviz.png",
      file_type: "png",
      plaintext_size_bytes: 4_812_900,
      net_udt_base: "25000000",
      fee_base: "375000",
      buyer_total_base: "25375000",
      salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
      status: "Pending",
    },
    {
      drop_id: "kd_01JFKAGIDROPDEMOZIP000002",
      filename: "studio-brand-kit.zip",
      file_type: "zip",
      plaintext_size_bytes: 12_582_912,
      net_udt_base: "50000000",
      fee_base: "750000",
      buyer_total_base: "50750000",
      salt_b64url: "m3N7pQ9rS2tU5vW8xY1zAA",
      status: "Pending",
    },
  ];
}

export function buildZipEntries(count: number): ZipEntryMeta[] {
  const entries: ZipEntryMeta[] = new Array(count);
  for (let i = 0; i < count; i += 1) {
    const folder = i % 5 === 0 ? "shaders" : i % 2 === 0 ? "textures" : "docs";
    const num = String(i).padStart(4, "0");
    entries[i] = {
      path: `${folder}/asset-${num}.dat`,
      size_bytes: 1024 + (i % 4096),
      sha256: `${num}${"ab".repeat(30)}`,
    };
  }
  return entries;
}

export function buildTelemetrySnapshot(
  overrides?: Partial<TelemetrySnapshotDto>
): TelemetrySnapshotDto {
  const now = Math.floor(Date.now() / 1000);
  return {
    nodes: [
      {
        name: "Buyer",
        online: true,
        status_label: "Online",
        local_balance_base: "800000000000",
        remote_balance_base: "200000000000",
        capacity_base: "1000000000000",
        outbound_percent: 80,
        channel_count: 1,
      },
      {
        name: "KagiDrop_LSP",
        online: true,
        status_label: "Online",
        local_balance_base: "1000000000000",
        remote_balance_base: "1000000000000",
        capacity_base: "2000000000000",
        outbound_percent: 50,
        channel_count: 2,
      },
      {
        name: "Seller",
        online: true,
        status_label: "Online",
        local_balance_base: "200000000000",
        remote_balance_base: "800000000000",
        capacity_base: "1000000000000",
        outbound_percent: 20,
        channel_count: 1,
      },
    ],
    channels: [
      {
        node_name: "Buyer",
        channel_id: `0x${"11".repeat(32)}`,
        online: true,
        local_balance_base: "800000000000",
        remote_balance_base: "200000000000",
        capacity_base: "1000000000000",
      },
      {
        node_name: "KagiDrop_LSP",
        channel_id: `0x${"11".repeat(32)}`,
        online: true,
        local_balance_base: "200000000000",
        remote_balance_base: "800000000000",
        capacity_base: "1000000000000",
      },
      {
        node_name: "KagiDrop_LSP",
        channel_id: `0x${"22".repeat(32)}`,
        online: true,
        local_balance_base: "800000000000",
        remote_balance_base: "200000000000",
        capacity_base: "1000000000000",
      },
      {
        node_name: "Seller",
        channel_id: `0x${"22".repeat(32)}`,
        online: true,
        local_balance_base: "200000000000",
        remote_balance_base: "800000000000",
        capacity_base: "1000000000000",
      },
    ],
    kpis: {
      cumulative_lsp_fees_base: "1125000",
      settled_drops: 3,
      auto_refunds_verified: 1,
    },
    rebalancer_mode: "auto",
    rebalancer_status: "Active",
    last_rebalance_unix: now - 120,
    buyer_below_threshold: false,
    threshold_percent: 25,
    target_percent: 60,
    recent_drops: [
      {
        drop_id: "kd_01JFKAGIDROPDEMOPNG000001",
        filename: "bali-villa-archviz.png",
        file_type: "png",
        is_demo: true,
        status: "Pending",
        net_udt_base: "25000000",
        fee_base: "375000",
        buyer_total_base: "25375000",
        created_at: now - 300,
        expires_at: now + 86_100,
        updated_at: now - 300,
      },
      {
        drop_id: "kd_01JFKAGIDROPDEMOZIP000002",
        filename: "studio-brand-kit.zip",
        file_type: "zip",
        is_demo: false,
        status: "Settled",
        net_udt_base: "50000000",
        fee_base: "750000",
        buyer_total_base: "50750000",
        created_at: now - 900,
        expires_at: now + 85_500,
        updated_at: now - 600,
      },
    ],
    ...overrides,
  };
}

export interface RuntimeErrorGuard {
  assertZeroErrors: () => void;
  setAllowedHttpStatuses: (statuses: number[]) => void;
}

/**
 * Captures uncaught `pageerror`, CSP violations, React hydration mismatches,
 * and unexpected `console.error` calls across every tested page.
 */
export async function attachRuntimeErrorGuard(
  page: Page,
  options?: { allowHttpErrorStatuses?: number[] }
): Promise<RuntimeErrorGuard> {
  const errors: string[] = [];
  let allowedStatuses = [...(options?.allowHttpErrorStatuses ?? [])];

  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (ev) => {
      console.error(
        `SecurityPolicyViolation: violatedDirective=${ev.violatedDirective} blockedURI=${ev.blockedURI}`
      );
    });
  });

  page.on("pageerror", (err) => {
    errors.push(`pageerror: ${err.message}`);
  });

  page.on("console", (msg) => {
    const text = msg.text();
    const type = msg.type();
    if (
      /hydrat(e|ion)|did not match|content[- ]security[- ]policy|securitypolicyviolation/i.test(
        text
      )
    ) {
      errors.push(`console.${type}(csp/hydration): ${text}`);
      return;
    }
    if (type === "error") {
      const isAllowedHttp = allowedStatuses.some(
        (status) =>
          text.includes(`status of ${status}`) ||
          text.includes(`HTTP ${status}`) ||
          text.includes(`Failed to load resource: the server responded with a status of ${status}`) ||
          (status === 503 &&
            /Firefox can[’']t establish a connection to the server at .*\/api\/drops\/[^/]+\/events/i.test(
              text
            ))
      );
      if (!isAllowedHttp) {
        errors.push(`console.error: ${text}`);
      }
    }
  });

  return {
    assertZeroErrors: () => {
      expect(errors, `Unexpected runtime/CSP/hydration errors:\n${errors.join("\n")}`).toEqual([]);
    },
    setAllowedHttpStatuses: (statuses: number[]) => {
      allowedStatuses = [...statuses];
    },
  };
}

export async function mockBaseSellerRoutes(
  page: Page,
  options?: {
    config?: PublicConfigDto;
    demoDrops?: DemoDropItemDto[];
  }
) {
  await page.route("**/api/config", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(options?.config ?? DEFAULT_PUBLIC_CONFIG),
    });
  });

  await page.route("**/api/demo-drops", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ drops: options?.demoDrops ?? buildDemoDropItems() }),
    });
  });
}
