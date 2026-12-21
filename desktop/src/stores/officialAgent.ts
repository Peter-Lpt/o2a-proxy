const hosts = new Map([
  ["codex", "api.openai.com"],
  ["claude", "api.anthropic.com"],
  ["dsh", "api.deepseek.com"],
]);

export interface AgentAccount {
  id: string;
  name?: string;
  openai_url?: string;
  anthropic_url?: string;
  image_url?: string;
  video_url?: string;
  speech_url?: string;
  transcription_url?: string;
}

// A label only. Reject mixed accounts, even if one endpoint is official.
export function canBind(kind: string, account: AgentAccount) {
  const host = hosts.get(kind);
  const urls = [account.openai_url, account.anthropic_url, account.image_url,
    account.video_url, account.speech_url, account.transcription_url].filter(Boolean);
  return !!host && !!account.id && urls.length > 0 && urls.every(raw => {
    try {
      const url = new URL(raw!);
      return url.origin === "https://" + host && !url.username && !url.password;
    } catch {
      return false;
    }
  });
}
