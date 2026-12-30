//! Local operator UI. The launcher never accepts or relays credential input.
use super::*;
use std::io::{BufRead, BufReader, Write};

#[cfg(windows)]
pub fn launch() -> io::Result<()> {
    launch_with(None)
}

#[cfg(windows)]
pub fn launch_with(prefill: Option<Prefill>) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, CREATE_NEW_CONSOLE, PROCESS_INFORMATION, STARTUPINFOW,
    };
    let path: Vec<_> = std::env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut command = String::from("myrmeon-control credentials setup-window");
    if let Some(prefill) = &prefill {
        command.push_str(&format!(" --venue {} --product {}", prefill.venue, prefill.product));
        if let Some(account) = &prefill.account {
            command.push_str(&format!(" --account {account}"));
        }
    }
    let mut args: Vec<_> = command.encode_utf16().chain([0]).collect();
    let mut startup = STARTUPINFOW::default();
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut child = PROCESS_INFORMATION::default();
    // No inherited handles, including any other pipes the Agent uses for transcript capture.
    if unsafe {
        CreateProcessW(
            path.as_ptr(),
            args.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NEW_CONSOLE,
            null(),
            null(),
            &startup,
            &mut child,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
    }
    println!(
        "已启动本机凭据窗口（PID {}）。保存后可用 credentials status 查看结果。",
        child.dwProcessId
    );
    Ok(())
}

#[cfg(not(windows))]
pub fn launch_with(prefill: Option<Prefill>) -> io::Result<()> {
    let _ = prefill;
    launch()
}

#[cfg(not(windows))]
pub fn launch() -> io::Result<()> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("请在本机终端运行 credentials setup"));
    }
    window()
}

struct Terminal {
    input: BufReader<File>,
    output: File,
}

impl Terminal {
    fn open() -> io::Result<Self> {
        #[cfg(windows)]
        let paths = ("CONIN$", "CONOUT$");
        #[cfg(not(windows))]
        let paths = ("/dev/tty", "/dev/tty");
        let input = BufReader::new(File::open(paths.0)?);
        let output = std::fs::OpenOptions::new().write(true).open(paths.1)?;
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            extern "system" {
                fn SetConsoleOutputCP(code_page: u32) -> i32;
            }
            if unsafe { SetConsoleOutputCP(65001) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { input, output })
    }

    fn line(&mut self, prompt: &str) -> Result<String> {
        write!(self.output, "{prompt} ")
            .and_then(|_| self.output.flush())
            .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
        let mut value = String::new();
        if self
            .input
            .read_line(&mut value)
            .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?
            == 0
        {
            return Err(error("CREDENTIAL_SETUP_CANCELLED"));
        }
        Ok(value.trim().to_owned())
    }

    fn select(&mut self, title: &str, items: &[&str]) -> Result<usize> {
        loop {
            writeln!(self.output, "\n{title}").map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
            for (index, item) in items.iter().enumerate() {
                writeln!(self.output, "  {}. {item}", index + 1)
                    .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
            }
            let answer = self.line("选择编号（0 取消）")?;
            if answer == "0" {
                return Err(error("CREDENTIAL_SETUP_CANCELLED"));
            }
            if let Some(n) = answer
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=items.len()).contains(n))
            {
                return Ok(n - 1);
            }
        }
    }
}

/// What the calling surface already chose. The trusted window still owns the
/// account identity and every secret; it only skips re-asking these choices.
#[derive(Clone, Debug)]
pub struct Prefill {
    pub venue: String,
    pub product: String,
    pub account: Option<String>,
}

impl Prefill {
    pub fn new(venue: &str, product: &str, account: Option<&str>) -> Option<Self> {
        let supported = matches!((venue, product),
            ("binance", "SPOT") | ("binance", "PERP") | ("polymarket", "PREDICTION_CLAIM"));
        if !supported {
            return None;
        }
        let account = account.filter(|value| id(value)).map(str::to_owned);
        Some(Self { venue: venue.into(), product: product.into(), account })
    }
}

pub fn window() -> io::Result<()> {
    window_with(None)
}

pub fn window_with(prefill: Option<Prefill>) -> io::Result<()> {
    let mut terminal = Terminal::open()?;
    writeln!(terminal.output, "Myrmeon · 本机实盘账户凭据")?;
    let result = Store::local().and_then(|store| wizard(&store, &mut terminal, prefill.as_ref()));
    match &result {
        Ok(account) => writeln!(
            terminal.output,
            "\n已保存 {}   凭据版本 {}   实盘发送 {}",
            account.str_field("account_id").unwrap(),
            account.int_field("revision").unwrap(),
            if account.bool_field("live_enabled") == Ok(true) {
                "已授权"
            } else {
                "关闭"
            }
        )?,
        Err(reason) => writeln!(terminal.output, "\n{reason}")?,
    }
    #[cfg(windows)]
    let _ = terminal.line("按 Enter 关闭窗口。");
    result.map(|_| ()).map_err(io::Error::other)
}

fn wizard(store: &Store, terminal: &mut Terminal, prefill: Option<&Prefill>) -> Result<Json> {
    let (venue, product) = match prefill.map(|p| (p.venue.as_str(), p.product.as_str())) {
        Some((venue, product)) => (venue, product),
        None => match terminal.select("市场", &["Binance 现货", "Binance USD-M 永续", "Polymarket"])? {
            0 => ("binance", "SPOT"),
            1 => ("binance", "PERP"),
            _ => ("polymarket", "PREDICTION_CLAIM"),
        },
    };
    if venue == "polymarket" {
        #[cfg(feature = "polymarket-native")]
        return polymarket_wizard(store, terminal, prefill.and_then(|p| p.account.as_deref()));
        #[cfg(not(feature = "polymarket-native"))]
        return Err(error("POLYMARKET_NATIVE_NOT_INSTALLED"));
    }
    let rotate = terminal.select("账户", &["新增账户", "更新已有账户凭据"])? == 1;
    let (account, expected, scope) = if rotate {
        let catalog = store.read()?;
        let mut matches = vec![];
        for (name, row) in catalog.rows()? {
            let bind = row.get("binding")
                .ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?;
            if string(bind, "environment")? == "LIVE"
                && string(bind, "venue")? == venue
                && string(bind, "product")? == product
            {
                matches.push((name.clone(), revision(row, "revision")?,
                    string(bind, "account_scope")?.to_owned()));
            }
        }
        drop(catalog);
        if matches.is_empty() {
            return Err(error("该市场尚无可选的实盘账户"));
        }
        let names: Vec<_> = matches.iter().map(|(name, _, _)| name.as_str()).collect();
        let index = terminal.select("选择本机账户", &names)?;
        matches.swap_remove(index)
    } else {
        let name = match prefill.and_then(|p| p.account.clone()) {
            Some(name) => name,
            None => terminal.line("本机账户名（小写字母、数字、-、_）")?,
        };
        if !id(&name) {
            return Err(error("INVALID_ACCOUNT_ID"));
        }
        if store.read()?.rows()?.contains_key(&name) {
            return Err(error("账户名已存在；请选择更新"));
        }
        (name, 0, String::new())
    };
    let mut request = SecretJson(
        Json::object()
            .set("action", Json::str("put"))
            .set("command_id", Json::str(local_command_id()?))
            .set("account_id", Json::str(account))
            .set("expected_revision", Json::int(expected))
            .set("venue", Json::str(venue))
            .set("product", Json::str(product))
            .set("environment", Json::str("LIVE"))
            .set("signature_type", Json::str(signature(venue, product)?))
            .set("account_scope", Json::str(&scope))
            .set("credentials", Json::object()),
    );
    let material = object(&mut request.0)?.get_mut("credentials").unwrap();
    *material = private_fields(&[("api_key", "API key"), ("hmac_secret", "HMAC secret")])?.0.clone();
    if !rotate {
        let material = request.0.get("credentials").unwrap();
        check_material(&request.0, material)?;
        let snapshot = live_account_snapshot(&request.0, material)?;
        writeln!(terminal.output, "\n只读查询结果：{}", snapshot.canonical_string())
            .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
        let observed = observed_identity(&snapshot)
            .ok_or_else(|| error("VENUE_IDENTITY_UNAVAILABLE_ACCOUNT_NOT_BOUND"))?;
        object(&mut request.0)?.insert("account_scope".into(), Json::str(observed));
    }
    let reply = apply(store, &request.0)?;
    reply
        .get("account")
        .cloned()
        .ok_or_else(|| error("INVALID_CREDENTIAL_RECEIPT"))
}

fn private_fields(fields: &[(&str, &str)]) -> Result<SecretJson> {
    let mut material = SecretJson(Json::object());
    for (field, label) in fields {
        let value = rpassword::prompt_password(format!("{label}（输入隐藏）："))
            .map_err(|_| error("LOCAL_SECRET_INPUT_CANCELLED"))?;
        if value.is_empty() { return Err(error("CREDENTIAL_SETUP_CANCELLED")); }
        object(&mut material.0)?.insert((*field).into(), Json::str(value));
    }
    Ok(material)
}

#[cfg(feature = "polymarket-native")]
fn polymarket_wizard(store: &Store, terminal: &mut Terminal, account_hint: Option<&str>) -> Result<Json> {
    use crate::polymarket::clob::{identify_live_wallet, live_key};
    use crate::polymarket::wallet::Wallet;

    let action = terminal.select("Polymarket 账户", &["新增账户", "使用已保存的凭据并核验",
        "轮换凭据（保留原资金钱包）", "更正无实盘责任的旧资金钱包绑定",
        "归档从未交易的旧版服务（保留钱包，撤销旧授权）"])?;
    let catalogue = store.read()?;
    let (account, expected, previous, saved) = if action == 0 {
        let name = match account_hint {
            Some(name) => name.to_owned(),
            None => terminal.line("本机账户名（小写字母、数字、-、_）")?,
        };
        if !id(&name) { return Err(error("INVALID_ACCOUNT_ID")); }
        if catalogue.rows()?.contains_key(&name) { return Err(error("账户名已存在；请选择已有账户操作")); }
        (name, 0, None, None)
    } else {
        let rows: Vec<_> = catalogue.rows()?.iter().filter(|(_, row)| {
            row.get("binding").is_some_and(|binding| binding.str_field("venue") == Ok("polymarket")
                && binding.str_field("environment") == Ok("LIVE"))
        }).collect();
        if rows.is_empty() { return Err(error("该市场尚无可选的实盘账户")); }
        let names: Vec<_> = rows.iter().map(|(name, _)| name.as_str()).collect();
        let (name, row) = rows[terminal.select("选择本机账户", &names)?];
        let revision = revision(row, "revision")?;
        if action == 3 { require_correctable(row)?; }
        let binding = row.get("binding").ok_or_else(|| error("INVALID_CREDENTIAL_CATALOGUE"))?.clone();
        let saved = if action == 3 {
            Some(SecretJson(slot_list(row)?.iter().find(|slot| slot.int_field("revision") == Ok(revision))
                .and_then(|slot| slot.get("material")).ok_or_else(|| error("CREDENTIAL_ACCOUNT_UNAVAILABLE"))?.clone()))
        } else { None };
        (name.clone(), revision, Some(binding), saved)
    };
    drop(catalogue);

    if action == 4 {
        let phrase = format!("ARCHIVE {account} {expected}");
        let prompt = format!(
            "仅用于旧版 Polymarket 空账户。确认已停用旧服务并离线备份，从未下单，且无待结算、赎回、费用或其他责任。\n\
             保留同一钱包和凭据，旧授权失效，需重新确认开户。不会发送交易。\n输入 {phrase} 确认，其他输入取消"
        );
        if terminal.line(&prompt)? != phrase { return Err(error("CREDENTIAL_SETUP_CANCELLED")); }
        return archive_empty_owner(store, &account, expected, live_account_snapshot);
    }
    if action == 1 {
        return verify_live(store, &Json::object().set("account_id", Json::str(account))
            .set("expected_revision", Json::int(expected)),
            |bind, material| observe_live_account(bind, material, Default::default()));
    }
    let material = match saved {
        Some(saved) => saved,
        None => {
            // Current Polymarket flow: the operator supplies only the wallet private
            // key. The L2 CLOB key/secret/passphrase are derived from an L1 signature.
            let private_key = rpassword::prompt_password("钱包私钥（输入隐藏）：")
                .map_err(|_| error("LOCAL_SECRET_INPUT_CANCELLED"))?;
            if private_key.is_empty() { return Err(error("CREDENTIAL_SETUP_CANCELLED")); }
            let key = crate::polymarket::clob::live_key(&private_key)?;
            let signer = crate::polymarket::signing::eoa_address(&key);
            let mut material = Json::object().set("private_key", Json::str(private_key));
            match crate::polymarket::clob::Clob::derive_credentials(
                &key, &format!("{signer:#x}"), std::time::Duration::from_secs(10))
            {
                Ok((api_key, api_secret, passphrase)) => {
                    material = material
                        .set("api_key", Json::str(api_key))
                        .set("api_secret", Json::str(api_secret))
                        .set("passphrase", Json::str(passphrase));
                    writeln!(terminal.output, "\n已从签名地址 {signer:#x} 自动派生 CLOB API 凭据。")
                        .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
                }
                Err(reason) => {
                    writeln!(terminal.output,
                        "\n无法自动派生 CLOB 凭据（{reason}）。\n只有在离线或接口不可达时才需要手动填写已有凭据。")
                        .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
                    let manual = private_fields(&[("api_key", "CLOB API key"),
                        ("api_secret", "CLOB API secret"), ("passphrase", "CLOB passphrase")])?;
                    for (field, value) in manual.0.as_object().cloned().unwrap_or_default() {
                        material = material.set(field, value);
                    }
                }
            }
            SecretJson(material)
        }
    };
    let selected = if action == 3 {
        Some(terminal.line("Polymarket 设置里的公开资金钱包地址（0x…）")?)
    } else {
        previous.as_ref().map(|binding| string(binding, "account_scope").map(str::to_owned)).transpose()?
    };
    let signer = crate::polymarket::signing::eoa_address(&live_key(material.0.str_field("private_key")?)?);
    if let Some(binding) = &previous {
        if (action != 3 || binding.get("signer_address").is_some()) && Wallet::configured(binding)?.signer != signer {
            return Err(error("POLYMARKET_ROTATION_REQUIRES_ORIGINAL_SIGNER"));
        }
    }
    let observed = match identify_live_wallet(&material.0, selected.as_deref()) {
        Err(reason) if action == 0 && ["POLYMARKET_FUNDING_WALLET_SELECTION_REQUIRED",
                                     "POLYMARKET_WALLET_NOT_DERIVED_FROM_SIGNER",
                                     "POLYGON_READ_RPC_UNAVAILABLE"]
            .iter().any(|code| reason.to_string().contains(code)) =>
        {
            let hint = terminal.line("需要确认目标。输入 Polymarket 设置里的公开资金钱包地址（0x…）")?;
            identify_live_wallet(&material.0, Some(&hint))?
        }
        outcome => outcome?,
    };
    writeln!(terminal.output, "\n已核验签名地址 {}\n资金钱包 {}\n钱包签名方式 {}",
        observed.signer, observed.funder, observed.kind.name())
        .map_err(|_| error("LOCAL_CONSOLE_UNAVAILABLE"))?;
    if terminal.line("输入 YES 保存此绑定，其他输入取消。")? != "YES" {
        return Err(error("CREDENTIAL_SETUP_CANCELLED"));
    }
    save_polymarket_wallet(store, &account, expected, &material.0, observed, action == 3)
}

#[cfg(feature = "polymarket-native")]
pub(super) fn archive_empty_owner(
    store: &Store, account: &str, expected: i64,
    observe: impl FnOnce(&Json, &Json) -> Result<Json>,
) -> Result<Json> {
    let blocked = || error("旧账或交易所状态不明，保留原登记。请核对旧服务与未决责任。");
    let _account = store.account_lock(account)?;
    let current = store.read()?;
    let old = current.rows()?.get(account).ok_or_else(blocked)?;
    let binding = old.get("binding").ok_or_else(blocked)?;
    if revision(old, "revision")? != expected || old.str_field("state") != Ok(CONFIGURED)
        || binding.str_field("venue") != Ok("polymarket") || binding.str_field("environment") != Ok("LIVE")
        || binding.str_field("product") != Ok("PREDICTION_CLAIM") {
        return Err(blocked());
    }
    let _funds = store.funds_lock(binding)?;
    let slot = slot_list(old)?.iter().find(|s| s.int_field("revision") == Ok(expected)).ok_or_else(blocked)?;
    let original = SecretJson(jsonutil::load(std::path::Path::new(string(slot, "service_config")?))?);
    let svc = &original.0;
    let reference = Reference::parse(svc.get("venue").ok_or_else(blocked)?)?.ok_or_else(blocked)?;
    if reference.id != account || reference.revision != expected
        || svc.str_field("mode") != Ok("LIVE") || svc.get("account_schema").is_some()
        || svc.get("capital_management").is_none()
        || slot.str_field("approved_lane_sha256") != Ok(Digest::of_json(svc).hex().as_str()) {
        return Err(blocked());
    }
    let status = jsonutil::load(std::path::Path::new(string(svc, "status_file")?))?;
    if status.str_field("risk_domain")? != slot.str_field("registered_risk_domain")?
        || !status.bool_field("economic_restore_complete")? || !status.bool_field("reconciled_in_memory")?
        || status.bool_field("unresolved_settlement")? || status.bool_field("historical_order_read_pending")?
        || status.int_field("journal_received")? != status.int_field("journal_durable")?
        || ["open_orders","archived_orders","fills","pending_events","gateway_claimed"].iter()
            .any(|key| status.int_field(key) != Ok(0)) {
        return Err(blocked());
    }
    let snapshot = read_account_in(store, account, observe)?;
    let readings = snapshot.get("readings").ok_or_else(blocked)?;
    let collateral = |name| readings.get(name).and_then(|v| v.get("data"))
        .and_then(|v| v.str_field("collateral_base_units").ok());
    if snapshot.str_field("binding_comparison") != Ok("MATCH")
        || collateral("balances").is_none() || collateral("balances") != collateral("polygon_collateral")
        || ["wallet_authority","private_authentication","balances","polygon_collateral"].iter()
            .any(|key| readings.get(key).is_none_or(|v| v.str_field("status") != Ok("OBSERVED"))) {
        return Err(blocked());
    }
    for (key, coverage) in [("positions","COMPLETE_OPEN_POSITIONS"), ("open_orders","COMPLETE_OPEN_ORDERS")] {
        let v = readings.get(key).ok_or_else(blocked)?;
        if v.str_field("status") != Ok("OBSERVED") || v.str_field("coverage") != Ok(coverage)
            || v.get("data").and_then(Json::as_array).is_none_or(|rows| !rows.is_empty()) {
            return Err(blocked());
        }
    }
    let next = expected.checked_add(1).ok_or_else(blocked)?;
    let now = jsonutil::now_ns();
    let _edit = store.edit_lock()?;
    let mut catalogue = store.read()?;
    if catalogue.rows()?.get(account) != Some(old) { return Err(blocked()); }
    let archive = object(&mut catalogue.0.0)?.entry("retired".into()).or_insert_with(Json::object);
    if object(archive)?.insert(format!("{account}:{expected}"), old.clone()).is_some() {
        return Err(blocked());
    }
    let fresh = Json::object().set("binding",binding.clone()).set("state",Json::str(CONFIGURED))
        .set("revision",Json::int(next)).set("updated_at_ns",Json::int(now))
        .set("owner",Json::Null).set("live_origin",Json::Null)
        .set("slots",Json::array(vec![Json::object().set("revision",Json::int(next))
            .set("used",Json::Bool(false)).set("last_verified_at_ns",Json::int(now))
            .set("material",slot.get("material").ok_or_else(blocked)?.clone())]));
    let receipt = view(account,&fresh)?;
    catalogue.rows_mut()?.insert(account.to_owned(),fresh);
    store.save(&catalogue)?;
    Ok(receipt)
}

#[cfg(feature = "polymarket-native")]
pub(super) fn save_polymarket_wallet(
    store: &Store, account: &str, expected: i64, material: &Json,
    wallet: crate::polymarket::wallet::Wallet, correction: bool,
) -> Result<Json> {
    let request = SecretJson(Json::object().set("action", Json::str("put"))
        .set("command_id", Json::str(local_command_id()?)).set("account_id", Json::str(account))
        .set("expected_revision", Json::int(expected)).set("venue", Json::str("polymarket"))
        .set("product", Json::str("PREDICTION_CLAIM")).set("environment", Json::str("LIVE"))
        .set("signature_type", Json::str(wallet.kind.name()))
        .set("account_scope", Json::str(format!("{:#x}", wallet.funder)))
        .set("signer_address", Json::str(format!("{:#x}", wallet.signer)))
        .set("credentials", material.clone()));
    apply_local(store, &request.0, correction, true)?.get("account").cloned()
        .ok_or_else(|| error("INVALID_CREDENTIAL_RECEIPT"))
}
