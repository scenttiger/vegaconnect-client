use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(not(any(target_os = "ios")))]
use crate::{common::API_LOG_INTERVAL, ui_interface::get_builtin_option, Connection};
use hbb_common::{
    config::{self, Config, LocalConfig},
    log,
    tokio::{self, sync::broadcast, time::Instant},
};
use base::config::keys;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const TIME_HEARTBEAT: Duration = Duration::from_secs(15);
const UPLOAD_SYSINFO_TIMEOUT: Duration = Duration::from_secs(120);
const TIME_CONN: Duration = Duration::from_secs(3);

#[cfg(not(any(target_os = "ios")))]
lazy_static::lazy_static! {
    static ref SENDER : Mutex<broadcast::Sender<Vec<i32>>> = Mutex::new(start_hbbs_sync());
    static ref PRO: Arc<Mutex<bool>> = Default::default();
}

#[cfg(not(any(target_os = "ios")))]
pub fn start() {
    let _sender = SENDER.lock().unwrap();
}

#[cfg(not(target_os = "ios"))]
pub fn signal_receiver() -> broadcast::Receiver<Vec<i32>> {
    SENDER.lock().unwrap().subscribe()
}

#[cfg(not(any(target_os = "ios")))]
fn start_hbbs_sync() -> broadcast::Sender<Vec<i32>> {
    let (tx, _rx) = broadcast::channel::<Vec<i32>>(16);
    std::thread::spawn(move || start_hbbs_sync_async());
    return tx;
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StrategyOptions {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub config_options: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra: HashMap<String, String>,
}

struct InfoUploaded {
    uploaded: bool,
    url: String,
    last_uploaded: Option<Instant>,
    id: String,
    username: Option<String>,
}

impl Default for InfoUploaded {
    fn default() -> Self {
        Self {
            uploaded: false,
            url: "".to_owned(),
            last_uploaded: None,
            id: "".to_owned(),
            username: None,
        }
    }
}

impl InfoUploaded {
    fn uploaded(url: String, id: String, username: String) -> Self {
        Self {
            uploaded: true,
            url,
            last_uploaded: None,
            id,
            username: Some(username),
        }
    }
}

#[cfg(not(any(target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
async fn start_hbbs_sync_async() {
    use hbb_common::sodiumoxide::crypto::sign;
    let mut interval = crate::rustdesk_interval(tokio::time::interval_at(
        Instant::now() + TIME_CONN,
        TIME_CONN,
    ));
    let mut last_sent: Option<Instant> = None;
    let mut info_uploaded = InfoUploaded::default();
    let mut sysinfo_ver = "".to_owned();
    let mut last_plan_refresh: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let url = heartbeat_url();
                let id = Config::get_id();
                if url.is_empty() {
                    *PRO.lock().unwrap() = false;
                    continue;
                }
                if config::option2bool("stop-service", &Config::get_option("stop-service")) {
                    continue;
                }
                // VegaConnect: перед heartbeat убеждаемся, что публичный ключ
                // устройства известен account-api — иначе сервер не сможет
                // проверить подпись и лимит сессий останется выключенным.
                register_device_pk_if_needed(&crate::ui_interface::get_api_server(), &id).await;
                // Раз в 5 минут обновляем тариф: смена плана админом должна
                // доезжать до клиента без перезапуска (от неё зависит, видна
                // ли адресная книга и какой лимит показывать).
                if last_plan_refresh
                    .map(|t| t.elapsed() >= Duration::from_secs(300))
                    .unwrap_or(true)
                {
                    let token = LocalConfig::get_option("access_token");
                    let api_server = crate::ui_interface::get_api_server();
                    if !token.is_empty()
                        && !api_server.is_empty()
                        && !crate::is_public(&api_server)
                    {
                        refresh_account_plan(&api_server, &token).await;
                        last_plan_refresh = Some(Instant::now());
                    }
                }
                let conns = Connection::alive_conns();
                if info_uploaded.uploaded && (url != info_uploaded.url || id != info_uploaded.id) {
                    info_uploaded.uploaded = false;
                    *PRO.lock().unwrap() = false;
                }
                // For Windows:
                // We can't skip uploading sysinfo when the username is empty, because the username may
                // always be empty before login. We also need to upload the other sysinfo info.
                //
                // https://github.com/rustdesk/rustdesk/discussions/8031
                // We still need to check the username after uploading sysinfo, because
                // 1. The username may be empty when logining in, and it can be fetched after a while.
                //    In this case, we need to upload sysinfo again.
                // 2. The username may be changed after uploading sysinfo, and we need to upload sysinfo again.
                //
                // The Windows session will switch to the last user session before the restart,
                // so it may be able to get the username before login.
                // But strangely, sometimes we can get the username before login,
                // we may not be able to get the username before login after the next restart.
                let mut v = crate::get_sysinfo();
                let sys_username = v["username"].as_str().unwrap_or_default().to_string();
                // Though the username comparison is only necessary on Windows,
                // we still keep the comparison on other platforms for consistency.
                let need_upload = (!info_uploaded.uploaded || info_uploaded.username.as_ref() != Some(&sys_username)) &&
                    info_uploaded.last_uploaded.map(|x| x.elapsed() >= UPLOAD_SYSINFO_TIMEOUT).unwrap_or(true);
                if need_upload {
                    v["version"] = json!(crate::VERSION);
                    v["id"] = json!(id);
                    v["uuid"] = json!(crate::encode64(hbb_common::get_uuid()));
                    let ab_name = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_NAME);
                    if !ab_name.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_NAME] = json!(ab_name);
                    }
                    let ab_tag = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_TAG);
                    if !ab_tag.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_TAG] = json!(ab_tag);
                    }
                    let ab_alias = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_ALIAS);
                    if !ab_alias.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_ALIAS] = json!(ab_alias);
                    }
                    let ab_password = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_PASSWORD);
                    if !ab_password.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_PASSWORD] = json!(ab_password);
                    }
                    let ab_note = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_NOTE);
                    if !ab_note.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_NOTE] = json!(ab_note);
                    }
                    let username = get_builtin_option(keys::OPTION_PRESET_USERNAME);
                    if !username.is_empty() {
                        v[keys::OPTION_PRESET_USERNAME] = json!(username);
                    }
                    let strategy_name = get_builtin_option(keys::OPTION_PRESET_STRATEGY_NAME);
                    if !strategy_name.is_empty() {
                        v[keys::OPTION_PRESET_STRATEGY_NAME] = json!(strategy_name);
                    }
                    let device_group_name = get_builtin_option(keys::OPTION_PRESET_DEVICE_GROUP_NAME);
                    if !device_group_name.is_empty() {
                        v[keys::OPTION_PRESET_DEVICE_GROUP_NAME] = json!(device_group_name);
                    }
                    let device_username = Config::get_option(keys::OPTION_PRESET_DEVICE_USERNAME);
                    if !device_username.is_empty() {
                        v["username"] = json!(device_username);
                    }
                    let device_name = Config::get_option(keys::OPTION_PRESET_DEVICE_NAME);
                    if !device_name.is_empty() {
                        v["hostname"] = json!(device_name);
                    }
                    let note = Config::get_option(keys::OPTION_PRESET_NOTE);
                    if !note.is_empty() {
                        v[keys::OPTION_PRESET_NOTE] = json!(note);
                    }
                    let v = v.to_string();
                    let mut hash = "".to_owned();
                    if crate::is_public(&url) {
                        use sha2::{Digest, Sha256};
                        let mut hasher = Sha256::new();
                        hasher.update(url.as_bytes());
                        hasher.update(&v.as_bytes());
                        let res = hasher.finalize();
                        hash = hbb_common::base64::encode(&res[..]);
                        let old_hash = config::Status::get("sysinfo_hash");
                        let ver = config::Status::get("sysinfo_ver"); // sysinfo_ver is the version of sysinfo on server's side
                        if hash == old_hash {
                            // When the api doesn't exist, Ok("") will be returned in test.
                            let samever = match crate::post_request(url.replace("heartbeat", "sysinfo_ver"), "".to_owned(), "").await {
                                Ok(x)  => {
                                    sysinfo_ver = x.clone();
                                    *PRO.lock().unwrap() = true;
                                    x == ver
                                }
                                _ => {
                                    false // to make sure Pro can be assigned in below post for old
                                            // hbbs pro not supporting sysinfo_ver, use false for ensuring
                                }
                            };
                            if samever {
                                info_uploaded = InfoUploaded::uploaded(url.clone(), id.clone(), sys_username);
                                log::info!("sysinfo not changed, skip upload");
                                continue;
                            }
                        }
                    }
                    match crate::post_request(url.replace("heartbeat", "sysinfo"), v, "").await {
                        Ok(x)  => {
                            if x == "SYSINFO_UPDATED" {
                                info_uploaded = InfoUploaded::uploaded(url.clone(), id.clone(), sys_username);
                                log::info!("sysinfo updated");
                                if !hash.is_empty() {
                                    config::Status::set("sysinfo_hash", hash);
                                    config::Status::set("sysinfo_ver", sysinfo_ver.clone());
                                }
                                *PRO.lock().unwrap() = true;
                            } else if x == "ID_NOT_FOUND" {
                                info_uploaded.last_uploaded = None; // next heartbeat will upload sysinfo again
                            } else {
                                info_uploaded.last_uploaded = Some(Instant::now());
                            }
                        }
                        _ => {
                            info_uploaded.last_uploaded = Some(Instant::now());
                        }
                    }
                }
                if conns.is_empty() && last_sent.map(|x| x.elapsed() < TIME_HEARTBEAT).unwrap_or(false) {
                    continue;
                }
                last_sent = Some(Instant::now());
                let mut v = Value::default();
                v["id"] = json!(id);
                v["uuid"] = json!(crate::encode64(hbb_common::get_uuid()));
                v["ver"] = json!(hbb_common::get_version_number(crate::VERSION));
                if !conns.is_empty() {
                    v["conns"] = json!(conns);
                }
                // VegaConnect: сообщаем серверу список активных ИСХОДЯЩИХ сессий
                // (к каким удалённым ПК мы сейчас подключены). Это НЕ `conns`
                // выше — те описывают ВХОДЯЩИЕ подключения к нам. account-api
                // сравнивает len(outgoing_conns) с лимитом по подписке и при
                // превышении возвращает `disconnect: [id...]`, который ниже
                // обрабатывается тем же механизмом, что и для `conns`.
                // См. ui_cm_interface::alive_outgoing_conn_ids.
                // VegaConnect: считаем исходящие сессии. У Flutter-клиента они
                // живут в crate::flutter::sessions (ключ — Uuid сессии), а
                // старый alive_outgoing_conn_ids() смотрел в CLIENTS, где
                // регистрируются только входящие, поэтому всегда был пуст.
                #[cfg(feature = "flutter")]
                let outgoing: Vec<String> =
                    crate::flutter::sessions::alive_outgoing_session_ids()
                        .iter()
                        .map(|id| id.to_string())
                        .collect();
                #[cfg(not(feature = "flutter"))]
                let outgoing: Vec<String> = crate::ui_cm_interface::alive_outgoing_conn_ids()
                    .iter()
                    .map(|id| id.to_string())
                    .collect();
                if !outgoing.is_empty() {
                    v["outgoing_conns"] = json!(outgoing);
                }

                // VegaConnect: подпись heartbeat. account-api сверяет её с
                // device_keys и только тогда считает лимит сессий подписки.
                // ts ограничен окном свежести на сервере (±5 минут).
                let ts = (hbb_common::get_time() / 1000).to_string();
                if let Some(sk) = sign::SecretKey::from_slice(&Config::get_key_pair().0) {
                    let signature =
                        sign::sign_detached(&heartbeat_signed_msg(&id, &ts, &outgoing), &sk);
                    v["ts"] = json!(ts);
                    v["signature"] = json!(crate::encode64(signature.to_bytes()));
                }

                let modified_at = LocalConfig::get_option("strategy_timestamp").parse::<i64>().unwrap_or(0);
                v["modified_at"] = json!(modified_at);
                let response = crate::post_request(url.clone(), v.to_string(), "").await;
                if let Err(err) = &response {
                    hbb_common::throttled_log!(API_LOG_INTERVAL, warn, "Heartbeat failed: {err:?}");
                }
                if let Ok(s) = response {
                    if let Ok(mut rsp) = serde_json::from_str::<HashMap::<&str, Value>>(&s) {
                        if rsp.remove("sysinfo").is_some() {
                            info_uploaded.uploaded = false;
                            config::Status::set("sysinfo_hash", "".to_owned());
                            log::info!("sysinfo required to forcely update");
                        }
                        let billing_note = rsp.remove("billing").and_then(|v| {
                            let plan = v.get("plan")?.as_str()?.to_owned();
                            let limit = v.get("limit").and_then(|x| x.as_u64());
                            Some((plan, limit))
                        });
                        if let Some(conns)  = rsp.remove("disconnect") {
                                // billing: сервер возвращает Uuid исходящих
                                // сессий сверх лимита подписки — предупреждаем
                                // и закрываем их.
                                #[cfg(feature = "flutter")]
                                if let Ok(ids) = serde_json::from_value::<Vec<String>>(conns.clone()) {
                                    let text = match (&billing_note, ids.len()) {
                                        (Some((plan, Some(limit))), n) => format!(
                                            "Тариф {}: не более {} одновременных подключений. \
                                             Лишние сессии ({}) будут закрыты.",
                                            plan_title(plan), limit, n),
                                        (Some((plan, None)), n) => format!(
                                            "Тариф {}: превышен лимит подключений. \
                                             Лишние сессии ({}) будут закрыты.",
                                            plan_title(plan), n),
                                        (None, n) => format!(
                                            "Превышен лимит одновременных подключений: \
                                             закрывается {}.",
                                            n),
                                    };
                                    log::info!("billing: {}", text);
                                    for raw in &ids {
                                        if let Ok(id) = uuid::Uuid::parse_str(raw) {
                                            crate::flutter::sessions::notify_session(id, &text);
                                        }
                                    }
                                    // Даём время прочитать сообщение, затем
                                    // закрываем в отдельном потоке (session_close
                                    // нельзя вызывать внутри tokio-runtime).
                                    std::thread::spawn(move || {
                                        std::thread::sleep(std::time::Duration::from_secs(5));
                                        crate::flutter::sessions::close_sessions(&ids);
                                    });
                                }
                                // Старый канал: входящие соединения (i32).
                                if let Ok(conns) = serde_json::from_value::<Vec<i32>>(conns) {
                                    SENDER.lock().unwrap().send(conns).ok();
                                }
                        }
                        if let Some(rsp_modified_at) = rsp.remove("modified_at") {
                            if let Ok(rsp_modified_at) = serde_json::from_value::<i64>(rsp_modified_at) {
                                if rsp_modified_at != modified_at {
                                    LocalConfig::set_option("strategy_timestamp".to_string(), rsp_modified_at.to_string());
                                }
                            }
                        }
                        if let Some(strategy) = rsp.remove("strategy") {
                            if let Ok(strategy) = serde_json::from_value::<StrategyOptions>(strategy) {
                                log::info!("strategy updated");
                                handle_config_options(strategy.config_options);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn heartbeat_url() -> String {
    let url = crate::common::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    if url.is_empty() || crate::is_public(&url) {
        return "".to_owned();
    }
    format!("{}/api/heartbeat", url)
}

fn handle_config_options(config_options: HashMap<String, String>) {
    let mut options = Config::get_options();
    let default_settings = config::DEFAULT_SETTINGS.read().unwrap().clone();
    config_options
        .iter()
        .map(|(k, v)| {
            // Priority: user config > default advanced options.
            // Only when default advanced options are also empty, remove user option (fallback to built-in default);
            // otherwise insert an empty value so user config remains present.
            if v.is_empty() && default_settings.get(k).map_or("", |v| v).is_empty() {
                options.remove(k);
            } else {
                options.insert(k.to_string(), v.to_string());
            }
        })
        .count();
    Config::set_options(options);
}

#[allow(unused)]
#[cfg(not(any(target_os = "ios")))]
pub fn is_pro() -> bool {
    PRO.lock().unwrap().clone()
}

// Fire-and-forget by design: the switch flow must not block on this POST.
// If the device clock is outside the server's accepted window, the server
// returns its current Unix time and this task re-signs and retries once.
#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn register_switch_grant(switch_uuid: String) {
    tokio::spawn(async move {
        let api_server = crate::ui_interface::get_api_server();
        if api_server.is_empty() || crate::is_public(&api_server) {
            return;
        }
        use hbb_common::sodiumoxide::crypto::{hash::sha256, sign};
        let switch_code = crate::encode64(sha256::hash(switch_uuid.as_bytes()).0);
        let switch_code_verifier = switch_code_verifier(&switch_code);
        let timestamp = (hbb_common::get_time() / 1000).to_string();
        let id = Config::get_id();
        let kp = Config::get_key_pair();
        let Some(sk) = sign::SecretKey::from_slice(&kp.0) else {
            log::error!("Failed to register switch grant: no device key");
            return;
        };
        let url = format!("{}/api/switch-grant", api_server);
        let mut timestamp = timestamp;
        for attempt in 0..2 {
            let signature = sign::sign_detached(
                &switch_grant_signed_msg(&id, &switch_code_verifier, &timestamp),
                &sk,
            );
            let body = json!({
                "id": &id,
                "switch_code_verifier": &switch_code_verifier,
                "timestamp": &timestamp,
                "signature": crate::encode64(signature.to_bytes()),
            })
            .to_string();
            let response = match crate::post_request(url.clone(), body, "").await {
                Ok(response) => response,
                Err(e) => {
                    log::error!("Failed to register switch grant: {}", e);
                    return;
                }
            };
            let response = match serde_json::from_str::<Value>(&response) {
                Ok(response) => response,
                Err(e) => {
                    log::error!("Failed to register switch grant: invalid response: {}", e);
                    return;
                }
            };
            match response.get("accepted").and_then(Value::as_bool) {
                Some(true) => return,
                Some(false) => {}
                None => {
                    log::error!("Failed to register switch grant: missing accepted response");
                    return;
                }
            }
            let Some(server_time) = response["server_time"].as_i64() else {
                log::error!("Failed to register switch grant: rejected by server");
                return;
            };
            if attempt == 0 {
                log::warn!("Switch grant timestamp rejected, retrying with server time");
                timestamp = server_time.to_string();
            } else {
                log::error!("Failed to register switch grant after retrying with server time");
            }
        }
    });
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn switch_code_verifier(switch_code: &str) -> String {
    use hbb_common::sodiumoxide::crypto::hash::sha256;

    let prefix = b"switch-grant-verifier\0";
    let mut msg = Vec::with_capacity(prefix.len() + switch_code.len());
    msg.extend_from_slice(prefix);
    msg.extend_from_slice(switch_code.as_bytes());
    crate::encode64(sha256::hash(&msg).0)
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn switch_grant_signed_msg(id: &str, switch_code_verifier: &str, timestamp: &str) -> Vec<u8> {
    let mut msg =
        Vec::with_capacity(13 + id.len() + 1 + switch_code_verifier.len() + 1 + timestamp.len());
    msg.extend_from_slice(b"switch-grant\0");
    msg.extend_from_slice(id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(switch_code_verifier.as_bytes());
    msg.push(0);
    msg.extend_from_slice(timestamp.as_bytes());
    msg
}

fn plan_title(code: &str) -> &str {
    match code {
        "vega" => "Vega",
        "alfa" => "Alfa",
        "sirius" => "Sirius",
        "internal" => "Internal",
        other => other,
    }
}

/// Байты для ed25519-подписи heartbeat (billing enforcement).
///
/// Формат обязан совпадать с сервером — account_api/enforcement.py::canonical_msg:
/// `"heartbeat" + \0 + peer_id + \0 + ts + \0 + json(outgoing_conns)`,
/// где JSON-список без пробелов, например `["uuid-1","uuid-2"]`. Пустой — `[]`.
fn heartbeat_signed_msg(peer_id: &str, ts: &str, outgoing_conns: &[String]) -> Vec<u8> {
    let conns_json = serde_json::to_string(outgoing_conns).unwrap_or_else(|_| "[]".to_owned());
    let mut msg = Vec::with_capacity(9 + 1 + peer_id.len() + 1 + ts.len() + 1 + conns_json.len());
    msg.extend_from_slice(b"heartbeat\0");
    msg.extend_from_slice(peer_id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(ts.as_bytes());
    msg.push(0);
    msg.extend_from_slice(conns_json.as_bytes());
    msg
}

/// Забирает с сервера тариф аккаунта и запоминает, доступна ли адресная
/// книга: на Vega она отключена, и UI прячет соответствующие вкладки.
async fn refresh_account_plan(api_server: &str, token: &str) {
    let url = format!("{}/api/currentUser", api_server);
    let header = format!("Authorization: Bearer {token}");
    match crate::post_request(url, "{}".to_owned(), &header).await {
        Ok(body) => {
            let Ok(v) = serde_json::from_str::<Value>(&body) else {
                return;
            };
            if let Some(ab) = v.get("address_book").and_then(|x| x.as_bool()) {
                LocalConfig::set_option(
                    "account_address_book".to_owned(),
                    if ab { "1" } else { "0" }.to_owned(),
                );
            }
            if let Some(plan) = v.get("plan").and_then(|x| x.as_str()) {
                LocalConfig::set_option("account_plan".to_owned(), plan.to_owned());
            }
            if let Some(limit) = v.get("session_limit") {
                LocalConfig::set_option(
                    "account_session_limit".to_owned(),
                    if limit.is_null() {
                        "0".to_owned() // 0 — безлимит
                    } else {
                        limit.to_string()
                    },
                );
            }
        }
        Err(err) => {
            hbb_common::throttled_log!(
                API_LOG_INTERVAL,
                warn,
                "billing: refresh account plan failed: {err:?}"
            );
        }
    }
}

/// VegaConnect: сообщает account-api публичный ключ устройства, чтобы сервер
/// мог проверять подпись heartbeat и применять лимит сессий по подписке.
///
/// Идемпотентно: сервер делает upsert по peer_id. Маркер включает начало
/// access_token, поэтому после входа в другой аккаунт регистрация повторится.
async fn register_device_pk_if_needed(api_server: &str, id: &str) {
    if api_server.is_empty() || crate::is_public(api_server) {
        return;
    }
    let token = LocalConfig::get_option("access_token");
    if token.is_empty() {
        return;
    }
    let kp = Config::get_key_pair();
    if kp.1.is_empty() {
        return;
    }
    let pk_b64 = crate::encode64(kp.1.clone());
    let token_prefix: String = token.chars().take(16).collect();
    let marker = format!("{id}:{pk_b64}:{token_prefix}");
    if LocalConfig::get_option("device_pk_registered") == marker {
        return;
    }
    let url = format!("{}/api/device/register-pk", api_server);
    let body = json!({"id": id, "pk_b64": pk_b64}).to_string();
    let header = format!("Authorization: Bearer {token}");
    match crate::post_request(url, body, &header).await {
        Ok(_) => {
            LocalConfig::set_option("device_pk_registered".to_owned(), marker);
            log::info!("billing: device public key registered");
            // Тот же токен подходит для чтения тарифа: от него зависит,
            // показывать ли адресную книгу.
            refresh_account_plan(api_server, &token).await;
        }
        Err(err) => {
            hbb_common::throttled_log!(
                API_LOG_INTERVAL,
                warn,
                "billing: register device key failed: {err:?}"
            );
        }
    }
}

#[cfg(all(
    test,
    feature = "flutter",
    not(any(target_os = "android", target_os = "ios"))
))]
mod tests {
    use super::{switch_code_verifier, switch_grant_signed_msg};

    #[test]
    fn test_switch_code_verifier_is_not_raw_switch_code() {
        let switch_code = "code-abc";
        let verifier = switch_code_verifier(switch_code);
        assert_ne!(verifier, switch_code);
        assert_eq!(verifier, switch_code_verifier(switch_code));
        assert_eq!(
            verifier,
            "dMIn3uiPe77XodFB5IKi7PrKJ7l7+zVquNn0ObSaHQc="
        );
    }

    #[test]
    fn test_switch_grant_signed_msg_layout() {
        let expected: Vec<u8> = [
            &b"switch-grant\0"[..],
            b"id1",
            b"\0",
            b"c1",
            b"\0",
            b"1700000000",
        ]
        .concat();
        assert_eq!(switch_grant_signed_msg("id1", "c1", "1700000000"), expected);
    }
}

/// Контракт подписи heartbeat с сервером (account_api/enforcement.py::canonical_msg).
/// Живёт вне `feature = "flutter"`: flutter-тестовая сборка требует
/// сгенерированного `bridge_generated.rs` (flutter_rust_bridge codegen).
#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod billing_signature_tests {
    #[test]
    fn heartbeat_signed_msg_matches_server_contract() {
        let ids = vec!["a".to_owned(), "b".to_owned()];
        let expected: Vec<u8> = [
            &b"heartbeat\0"[..],
            b"123",
            b"\0",
            b"1700000000",
            b"\0",
            b"[\"a\",\"b\"]",
        ]
        .concat();
        assert_eq!(
            super::heartbeat_signed_msg("123", "1700000000", &ids),
            expected
        );
        let empty: Vec<u8> = [
            &b"heartbeat\0"[..],
            b"123",
            b"\0",
            b"1700000000",
            b"\0",
            b"[]",
        ]
        .concat();
        assert_eq!(super::heartbeat_signed_msg("123", "1700000000", &[]), empty);
    }
}
