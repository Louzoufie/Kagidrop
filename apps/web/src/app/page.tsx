import { connection } from "next/server";

export default async function HomePage() {
  await connection();

  return (
    <main id="main-content" className="mx-auto max-w-[1360px] px-6 py-12">
      <h1 className="text-2xl font-medium tracking-tight text-[#EDEDED]">
        KagiDrop Studio
      </h1>
      <p className="mt-2 text-sm text-[#A1A1A6]">
        Monorepo scaffold ready. Full Machined Vault UI shell and Seller Studio arrive in Stories 1.3 and 2.4.
      </p>
    </main>
  );
}
