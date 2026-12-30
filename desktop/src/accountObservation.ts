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
    case "BINANCE_ACCESS_DENIED_2015":
      return [zh ? "币安拒绝访问（-2015）" : "Binance denied access (-2015)", zh
        ? "请核对 API 密钥是否有效、当前出口 IP 是否在允许列表内，以及密钥是否有对应账户和产品的读取权限。币安未指明具体原因。"
        : "Check that the API key is valid, the outbound IP is allowed, and the key can read this account and product. Binance did not specify which check failed."];
    case "CLOB_AUTH_REJECTED":
      return [zh ? "认证被拒绝" : "Authentication rejected", zh
        ? "Polymarket 拒绝了账户认证。请核对系统时间，以及 API 凭据是否属于当前签名钱包。"
        : "Polymarket rejected authentication. Check the system clock and that the API credentials belong to the signing wallet."];
    case "CLOB_AUTH_ACCESS_DENIED":
      return [zh ? "访问受限" : "Access denied", zh
        ? "Polymarket 拒绝访问账户接口。请核对服务可用地区和访问权限。"
        : "Polymarket denied access to the account endpoint. Check regional availability and permissions."];
    case "CLOB_AUTH_RATE_LIMITED":
      return [zh ? "请求过于频繁" : "Rate limited", zh
        ? "Polymarket 暂时限制了查询频率。请稍后再刷新账号连接状态。"
        : "Polymarket limited account requests. Wait before refreshing the connection."];
    case "CLOB_SIGNER_KEY_NOT_LISTED":
      return [zh ? "密钥未匹配" : "Key not listed", zh
        ? "当前签名钱包的 API 密钥列表中没有已保存的密钥。请核对钱包和凭据是否配套。"
        : "The saved API key is absent from the signing wallet’s key list. Check the wallet and credentials."];
    case "CLOB_AUTH_RESPONSE_UNAVAILABLE":
      return [zh ? "认证响应不可用" : "No valid authentication response", zh
        ? "未收到可核实的 Polymarket 账户认证响应。请检查网络与代理后重试，暂时无法判断凭据是否有效。"
        : "No usable authentication response from Polymarket. Check the connection and proxy before retrying. Credential validity is unknown."];
    case "CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED":
      return [zh ? "签名钱包未核实" : "Signing wallet unverified", zh
        ? "未能确认 Polymarket API 密钥与签名钱包的关联。请先刷新账号连接状态，再根据结果处理。"
        : "Could not verify the Polymarket API key against the signing wallet. Refresh the account connection first."];
    case "POLYMARKET_SIGNER_KEY_MISMATCH":
      return [zh ? "签名地址不匹配" : "Signer mismatch", zh
        ? "本机签名地址与账户绑定不一致。请核对所选钱包和账户。"
        : "The local signer differs from the linked account. Check the wallet and account selection."];
    case "POLYMARKET_WALLET_AUTHORITY_UNVERIFIED":
      return [zh ? "钱包权限未核实" : "Wallet authority unverified", zh
        ? "无法通过 Polygon 核实签名钱包对资金钱包的权限。请检查节点连接和钱包绑定。"
        : "Polygon could not verify the signer’s authority over the funding wallet. Check the node connection and wallet binding."];
    case "ACCOUNT_IDENTITY_UNVERIFIED":
    case "ACCOUNT_IDENTITY_UNOBSERVED":
      return [zh ? "身份未核实" : "Identity unverified", zh
        ? "尚未取得可核实的账户身份。请点击「账号连接状态刷新」获取最新结果。"
        : "The account identity is unverified. Use Refresh account connection to get the latest result."];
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
