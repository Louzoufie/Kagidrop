import type { Metadata } from "next";
import { connection } from "next/server";
import { BuyerDeliveryVault } from "@/components/buyer/buyer-delivery-vault";

export const metadata: Metadata = {
  title: "Drop Delivery | KagiDrop",
  description:
    "Verify the signed Attestation Manifest, inspect pre-payment previews, and settle atomically via UDT Hold Invoice.",
};

export default async function BuyerDropPage({
  params,
}: {
  params: Promise<{ id: string }>;
}) {
  await connection();
  const { id } = await params;

  return (
    <div data-route-scroll-padding="buyer">
      <BuyerDeliveryVault dropId={id} />
    </div>
  );
}
