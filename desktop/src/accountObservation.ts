import type { AccountObservation, AccountStatus } from "./api";

type Language = "zh" | "en";

export function observationMatches(account: AccountStatus, observation?: AccountObservation) {
  return observation?.identity_comparison === "MATCH" && account.revision != null
    && observation.credential_revision === account.revision;
}

export function balanceCurrent(account: AccountStatus, observation: AccountObservation) {
  return account.venue === "polymarket" ? observation.collateral?.current === true : observation.balances.current;
}

export function accountIssue(error: unknown, language: Language) {
  const zh = language === "zh";
  const code = typeof error === "object" && error && "code" in error ? error.code : error;
  switch (code) {
    case "ACCOUNT_NETWORK_UNAVAILABLE":
    case "NETWORK_TIMEOUT":
      return [zh ? "网络不可用" : "Network unavailable", zh
        ? "无法连接交易所。请检查网络和代理设置，再刷新账户。"
        : "Cannot reach the exchange. Check your network and proxy settings, then refresh the account."];
    case "ACCOUNT_IDENTITY_MISMATCH":
      return [zh ? "身份不匹配" : "Identity mismatch", zh
        ? "交易所返回的身份与已绑定账户不符。请核对账户和凭据。"
        : "The exchange returned a different identity. Check the linked account and credentials."];
    case "ACCOUNT_IDENTITY_UNVERIFIED":
    case "ACCOUNT_IDENTITY_UNOBSERVED":
      return [zh ? "身份未核实" : "Identity unverified", zh
        ? "暂时无法核实账户身份。请刷新账户，若仍失败请核对凭据。"
        : "Identity could not be verified. Refresh the account and check credentials if the problem persists."];
    case "ACCOUNT_COMMAND_TIMEOUT":
      return [zh ? "读取超时" : "Read timed out", zh ? "读取超时，请稍后刷新账户。" : "Read timed out. Refresh the account shortly."];
    case "ACCOUNT_ID_INVALID":
      return [zh ? "账户名无效" : "Invalid name", zh ? "账户名仅限小写字母、数字、短横线和下划线。" : "Use lowercase letters, digits, hyphens and underscores for the account name."];
    default:
      return [zh ? "读取失败" : "Read failed", zh ? "账户操作失败，请检查本机服务和账户配置后重试。" : "Account operation failed. Check the local service and account settings, then retry."];
  }
}

export function observationIssue(account: AccountStatus, observation: AccountObservation, language: Language) {
  if (observation.identity_comparison === "MISMATCH") return accountIssue("ACCOUNT_IDENTITY_MISMATCH", language);
  if (observation.last_error) return accountIssue(observation.last_error, language);
  if (!observationMatches(account, observation)) return accountIssue("ACCOUNT_IDENTITY_UNVERIFIED", language);
  return null;
}
