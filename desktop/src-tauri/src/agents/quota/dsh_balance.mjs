// One-shot host plugin loaded only inside the official dsh process.
// Do not request profile, session or authentication details.
export const name = "vibebar-balance";
export const inject = ["deepseekAccount"];

export async function apply(ctx) {
  const wallets = (items) => items.map(({ currency, balance }) => ({ currency, balance }));
  let result = { status: "failed" };
  try {
    const data = await ctx.deepseekAccount.getBalance({
      version: process.env.VIBEBAR_DSH_VERSION,
      locale: Intl.DateTimeFormat().resolvedOptions().locale,
      timezoneOffsetSeconds: -new Date().getTimezoneOffset() * 60,
    });
    if (data === null) result = { status: "signed-out" };
    else if (data.status === "ready") {
      result = { status: "ready", recharge: wallets(data.value), bonus: wallets(data.bonusWallets) };
    }
  } catch {
    // Never forward raw errors or other account data to the parent.
  }
  process.stdout.write("VIBEBAR_DSH=" + JSON.stringify(result) + "\n", () => process.exit(0));
}
