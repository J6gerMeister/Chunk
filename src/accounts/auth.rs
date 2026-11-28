//! Microsoft device authorization -> Xbox user -> XSTS -> Minecraft entitlement
//! and profile validation. Workers only. No secrets are sent to UI or logs.
use super::{AccountRecord, Credentials, Face, Progress, Stage, check_cancel, now};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::{Mutex, atomic::AtomicU8},
    time::{Duration, Instant},
};

pub(super) const DEVICE: &str =
    "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
pub(super) const TOKEN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
pub(super) const XBOX: &str = "https://user.auth.xboxlive.com/user/authenticate";
pub(super) const XSTS: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
pub(super) const MINECRAFT: &str =
    "https://api.minecraftservices.com/authentication/login_with_xbox";
pub(super) const OWNERSHIP: &str = "https://api.minecraftservices.com/entitlements/mcstore";
pub(super) const PROFILE: &str = "https://api.minecraftservices.com/minecraft/profile";
const SCOPE: &str = "XboxLive.signin offline_access";
const LIMIT: u64 = 1024 * 1024;

pub(super) enum Body {
    None,
    Form(Vec<(String, String)>),
    Json(Value),
}
pub(super) struct Request {
    pub url: String,
    pub body: Body,
    pub bearer: Option<String>,
}
pub(super) struct Response {
    pub status: u16,
    pub bytes: Vec<u8>,
}
pub(super) trait Transport: Send + Sync {
    fn send(&self, request: Request) -> Result<Response, String>;
    fn wait(&self, duration: Duration, cancel: &AtomicU8) -> Result<(), String> {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            check_cancel(cancel)?;
            std::thread::sleep(
                Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())),
            );
        }
        check_cancel(cancel)
    }
}
pub(super) struct OfficialTransport;
impl Transport for OfficialTransport {
    fn send(&self, request: Request) -> Result<Response, String> {
        let agent = crate::minecraft::http::client();
        let response = match request.body {
            Body::None => {
                let accept = if request
                    .url
                    .starts_with("https://textures.minecraft.net/texture/")
                {
                    "image/png"
                } else {
                    "application/json"
                };
                let mut builder = agent.get(&request.url).header("Accept", accept);
                if let Some(token) = request.bearer {
                    builder = builder.header("Authorization", &format!("Bearer {token}"));
                }
                builder.config().http_status_as_error(false).build().call()
            }
            Body::Form(form) => agent
                .post(&request.url)
                .header("Accept", "application/json")
                .config()
                .http_status_as_error(false)
                .build()
                .send_form(form.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
            Body::Json(value) => {
                let bytes = serde_json::to_vec(&value)
                    .map_err(|_| "Could not encode authentication request")?;
                agent
                    .post(&request.url)
                    .header("Accept", "application/json")
                    .header("Content-Type", "application/json")
                    .header("x-xbl-contract-version", "1")
                    .config()
                    .http_status_as_error(false)
                    .build()
                    .send(bytes)
            }
        }
        .map_err(|_| "Authentication request failed. Check your connection and retry.")?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Could not read authentication response")?;
        if bytes.len() as u64 > LIMIT {
            return Err("Authentication response exceeds its size limit".into());
        }
        Ok(Response { status, bytes })
    }
}

pub(super) fn client_id() -> Result<String, String> {
    let id=std::env::var("CHUNK_MICROSOFT_CLIENT_ID").ok().or_else(||option_env!("CHUNK_MICROSOFT_CLIENT_ID").map(str::to_owned))
        .filter(|s|!s.trim().is_empty()).ok_or("Microsoft sign-in is unconfigured. Set CHUNK_MICROSOFT_CLIENT_ID to Chunk's registered public application (client) ID, then restart Chunk.")?;
    validate_client_id(&id)?;
    Ok(id.trim().to_ascii_lowercase())
}
pub(super) fn validate_client_id(id: &str) -> Result<(), String> {
    let id = id.trim();
    if id.len() != 36
        || id.bytes().filter(|b| *b != b'-').all(|b| b == b'0')
        || !id.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("Microsoft client ID must be a public application UUID; do not provide a client secret.".into());
    }
    Ok(())
}
#[derive(Clone)]
pub struct DevicePrompt {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: u64,
}
#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}
fn default_interval() -> u64 {
    5
}
#[derive(Deserialize)]
struct MicrosoftToken {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    token_type: String,
    expires_in: u64,
}
#[derive(Deserialize)]
struct XboxToken {
    #[serde(rename = "Token")]
    token: String,
    #[serde(rename = "DisplayClaims")]
    claims: Claims,
}
#[derive(Deserialize)]
struct Claims {
    xui: Vec<UserHash>,
}
#[derive(Deserialize)]
struct UserHash {
    uhs: String,
    #[serde(default)]
    xid: String,
}
#[derive(Deserialize)]
struct MinecraftToken {
    access_token: String,
    expires_in: u64,
    token_type: String,
}
#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
    #[serde(default)]
    skins: Vec<Skin>,
}
#[derive(Deserialize)]
struct Skin {
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
}

fn parse<T: serde::de::DeserializeOwned>(response: Response, stage: &str) -> Result<T, String> {
    if response.status != 200 {
        if stage == "Microsoft refresh"
            && response.status == 400
            && serde_json::from_slice::<Value>(&response.bytes)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
                .is_some_and(|code| code == "invalid_grant" || code == "interaction_required")
        {
            return Err("Microsoft refresh credentials expired or were revoked. Sign in again from Accounts.".into());
        }
        let reason = match response.status {
            401 => "Authorization expired or was rejected; sign in again.",
            403 => {
                "Access denied. Check the app's Xbox/Minecraft API approval and the account's permissions."
            }
            404 => "No Minecraft Java profile is available for this account.",
            429 => "Too many requests; wait before retrying.",
            _ => "The authentication service returned an unexpected response.",
        };
        return Err(format!("{stage}: HTTP {}. {reason}", response.status));
    }
    serde_json::from_slice(&response.bytes)
        .map_err(|_| format!("{stage}: invalid or incomplete response"))
}
fn token(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 65536 || value.chars().any(char::is_control) {
        Err("Authentication service returned an invalid token".into())
    } else {
        Ok(())
    }
}
fn lifetime(value: u64) -> Result<(), String> {
    if value == 0 || value > 604800 {
        Err("Invalid authentication token lifetime".into())
    } else {
        Ok(())
    }
}
fn progress(state: &Mutex<Progress>, stage: Stage) {
    let mut p = state.lock().unwrap_or_else(|e| e.into_inner());
    p.stage = stage;
}
fn send(
    http: &dyn Transport,
    url: &str,
    body: Body,
    bearer: Option<&str>,
    cancel: &AtomicU8,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    let result = http.send(Request {
        url: url.into(),
        body,
        bearer: bearer.map(str::to_owned),
    })?;
    check_cancel(cancel)?;
    Ok(result)
}
fn form(pairs: &[(&str, &str)]) -> Body {
    Body::Form(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}
pub(super) fn verification_uri(uri: &str) -> Result<(), String> {
    let uri: ureq::http::Uri = uri
        .parse()
        .map_err(|_| "Invalid Microsoft verification URL")?;
    if uri.scheme_str() != Some("https")
        || uri.port_u16().is_some()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        || !matches!(
            uri.host(),
            Some(
                "microsoft.com"
                    | "www.microsoft.com"
                    | "login.microsoftonline.com"
                    | "login.live.com"
            )
        )
    {
        return Err("Microsoft verification URL must use an official HTTPS host".into());
    }
    Ok(())
}
fn xbox_token(response: Response, stage: &str) -> Result<(String, String, String), String> {
    if response.status == 401 {
        let value: Value = serde_json::from_slice(&response.bytes).unwrap_or(Value::Null);
        let reason = match value.get("XErr").and_then(Value::as_u64) {
            Some(2148916233) => "Create an Xbox profile for this Microsoft account first.",
            Some(2148916238) => {
                "This account requires a Microsoft family/parental permission setup."
            }
            Some(2148916235) => "Xbox Live is unavailable in the account's region.",
            Some(2148916234) => "Accept the Xbox terms of service for this account first.",
            _ => "Xbox authorization failed; check account restrictions and app permissions.",
        };
        return Err(format!("{stage}: {reason}"));
    }
    let value: XboxToken = parse(response, stage)?;
    token(&value.token)?;
    if value.claims.xui.len() != 1 {
        return Err(format!("{stage}: invalid user hash claims"));
    }
    let claim = value.claims.xui.into_iter().next().unwrap();
    let hash = claim.uhs;
    token(&hash)?;
    if !claim.xid.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid Xbox account ID".into());
    }
    Ok((value.token, hash, claim.xid))
}
pub(super) struct Verified {
    pub record: AccountRecord,
    pub credentials: Credentials,
    pub access_token: String,
    pub xuid: String,
    pub face: Option<Face>,
    pub warnings: Vec<String>,
}

pub(super) fn authenticate(
    http: &dyn Transport,
    client: &str,
    refresh: Option<&Credentials>,
    state: &Mutex<Progress>,
    cancel: &AtomicU8,
) -> Result<Verified, String> {
    validate_client_id(client)?;
    progress(state, Stage::Microsoft);
    let mut msa: MicrosoftToken = if let Some(old) = refresh {
        parse(
            send(
                http,
                TOKEN,
                form(&[
                    ("client_id", client),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &old.refresh_token),
                    ("scope", SCOPE),
                ]),
                None,
                cancel,
            )?,
            "Microsoft refresh",
        )?
    } else {
        let code: DeviceCode = parse(
            send(
                http,
                DEVICE,
                form(&[("client_id", client), ("scope", SCOPE)]),
                None,
                cancel,
            )?,
            "Microsoft device authorization",
        )?;
        token(&code.device_code)?;
        verification_uri(&code.verification_uri)?;
        if code.expires_in == 0
            || code.expires_in > 3600
            || code.interval == 0
            || code.interval > 60
            || code.user_code.is_empty()
            || code.user_code.len() > 64
            || !code
                .user_code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b' ')
        {
            return Err("Invalid Microsoft device authorization response".into());
        }
        {
            let mut p = state.lock().unwrap_or_else(|e| e.into_inner());
            p.stage = Stage::WaitingForBrowser;
            p.device = Some(DevicePrompt {
                user_code: code.user_code,
                verification_uri: code.verification_uri,
                expires_at: now() + code.expires_in,
            });
        }
        let deadline = Instant::now() + Duration::from_secs(code.expires_in);
        let mut interval = code.interval;
        loop {
            http.wait(Duration::from_secs(interval), cancel)?;
            if Instant::now() >= deadline {
                return Err("Microsoft authorization expired. Start sign-in again.".into());
            }
            let response = send(
                http,
                TOKEN,
                form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", client),
                    ("device_code", &code.device_code),
                ]),
                None,
                cancel,
            )?;
            if response.status == 200 {
                break parse(response, "Microsoft token")?;
            }
            let error: Value = serde_json::from_slice(&response.bytes)
                .map_err(|_| "Microsoft token: malformed response")?;
            match error.get("error").and_then(Value::as_str) {
                Some("authorization_pending")=>continue,
                Some("slow_down")=>{interval=interval.saturating_add(5).min(120);continue;}
                Some("authorization_declined"|"access_denied")=>return Err("Microsoft sign-in was cancelled or declined.".into()),
                Some("expired_token")=>return Err("Microsoft authorization expired. Start sign-in again.".into()),
                Some("invalid_client"|"unauthorized_client")=>return Err("Microsoft rejected Chunk's client registration. Check public-client/device-flow and Xbox/Minecraft permissions.".into()),
                _=>return Err(format!("Microsoft token request failed (HTTP {}). Start sign-in again.",response.status)),
            }
        }
    };
    if msa.refresh_token.is_empty() {
        if let Some(old) = refresh {
            msa.refresh_token = old.refresh_token.clone();
        }
    }
    token(&msa.access_token)?;
    token(&msa.refresh_token)?;
    lifetime(msa.expires_in)?;
    if !msa.token_type.eq_ignore_ascii_case("bearer") {
        return Err("Unsupported Microsoft token type".into());
    }
    progress(state, Stage::Xbox);
    let (xbox, hash, _) = xbox_token(
        send(
            http,
            XBOX,
            Body::Json(
                json!({"Properties":{"AuthMethod":"RPS","SiteName":"user.auth.xboxlive.com","RpsTicket":format!("d={}",msa.access_token)},"RelyingParty":"http://auth.xboxlive.com","TokenType":"JWT"}),
            ),
            None,
            cancel,
        )?,
        "Xbox sign-in",
    )?;
    progress(state, Stage::Xsts);
    let (xsts, xsts_hash, xuid) = xbox_token(
        send(
            http,
            XSTS,
            Body::Json(
                json!({"Properties":{"SandboxId":"RETAIL","UserTokens":[xbox]},"RelyingParty":"rp://api.minecraftservices.com/","TokenType":"JWT"}),
            ),
            None,
            cancel,
        )?,
        "Xbox security authorization",
    )?;
    if hash != xsts_hash {
        return Err("Xbox authorization changed the account identity; sign-in rejected".into());
    }
    progress(state, Stage::Minecraft);
    let mc: MinecraftToken = parse(
        send(
            http,
            MINECRAFT,
            Body::Json(json!({"identityToken":format!("XBL3.0 x={hash};{xsts}")})),
            None,
            cancel,
        )?,
        "Minecraft sign-in",
    )?;
    token(&mc.access_token)?;
    lifetime(mc.expires_in)?;
    let expires_at = now() + mc.expires_in;
    if !mc.token_type.eq_ignore_ascii_case("bearer") {
        return Err("Unsupported Minecraft token type".into());
    }
    let profile = verify_profile(http, &mc.access_token, state, cancel)?;
    let id = profile.id.replace('-', "").to_ascii_lowercase();
    if refresh.is_some_and(|old| old.profile_id != id || old.client_id != client) {
        return Err("Refreshed account identity does not match the selected account".into());
    }
    let mut warnings = vec![];
    let skin_url = profile
        .skins
        .into_iter()
        .find(|s| s.state == "ACTIVE")
        .and_then(|s| match skin_url(&s.url) {
            Ok(url) => Some(url),
            Err(_) => {
                warnings.push("The profile's official skin texture is unavailable.".into());
                None
            }
        });
    progress(state, Stage::Skin);
    let face = skin_url
        .as_ref()
        .and_then(|url| match fetch_face(http, url, cancel) {
            Ok(face) => Some(face),
            Err(_) => {
                warnings.push("Signed in, but the official skin could not be loaded.".into());
                None
            }
        });
    check_cancel(cancel)?;
    let record = AccountRecord {
        id: id.clone(),
        username: profile.name,
        skin_url,
        verified_at: now(),
        expires_at,
        credential_key: crate::instances::new_id(),
        client_id: client.into(),
    };
    let credentials = Credentials {
        profile_id: id,
        client_id: client.into(),
        refresh_token: msa.refresh_token,
    };
    Ok(Verified {
        access_token: mc.access_token,
        xuid,
        record,
        credentials,
        face,
        warnings,
    })
}
/// Shared entitlement/profile checks for sign-in and cached launch sessions.
fn verify_profile(
    http: &dyn Transport,
    access_token: &str,
    state: &Mutex<Progress>,
    cancel: &AtomicU8,
) -> Result<Profile, String> {
    token(access_token)?;
    progress(state, Stage::Ownership);
    let ownership: Value = parse(
        send(http, OWNERSHIP, Body::None, Some(access_token), cancel)?,
        "Minecraft ownership",
    )?;
    let owns = ownership
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|v| {
                matches!(
                    v.get("name").and_then(Value::as_str),
                    Some("game_minecraft" | "product_minecraft")
                )
            })
        });
    if !owns {
        return Err("This account has no confirmed Minecraft Java Edition entitlement.".into());
    }
    progress(state, Stage::Profile);
    let profile: Profile = parse(
        send(http, PROFILE, Body::None, Some(access_token), cancel)?,
        "Minecraft profile",
    )?;
    let id = profile.id.replace('-', "").to_ascii_lowercase();
    super::validate_profile(&id, &profile.name)?;
    Ok(profile)
}
pub(super) fn validate_session(
    http: &dyn Transport,
    access_token: &str,
    expected_id: &str,
    state: &Mutex<Progress>,
    cancel: &AtomicU8,
) -> Result<String, String> {
    let profile = verify_profile(http, access_token, state, cancel)?;
    if profile.id.replace('-', "").to_ascii_lowercase() != expected_id {
        return Err("Minecraft session profile does not match the selected account".into());
    }
    Ok(profile.name)
}
pub(super) fn skin_url(url: &str) -> Result<String, String> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Invalid official skin URL")?;
    let hash = uri
        .path()
        .strip_prefix("/texture/")
        .ok_or("Invalid skin texture path")?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || uri.host() != Some("textures.minecraft.net")
        || uri.port_u16().is_some()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        || uri.query().is_some()
        || !(32..=64).contains(&hash.len())
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Skin texture must come from Mojang's official texture host".into());
    }
    Ok(format!("https://textures.minecraft.net/texture/{hash}"))
}
pub(super) fn fetch_face(
    http: &dyn Transport,
    url: &str,
    cancel: &AtomicU8,
) -> Result<Face, String> {
    let response = send(http, &skin_url(url)?, Body::None, None, cancel)?;
    if response.status != 200 {
        return Err("Official skin download failed".into());
    }
    face_from_png(&response.bytes)
}
pub(super) fn face_from_png(bytes: &[u8]) -> Result<Face, String> {
    if bytes.len() < 24
        || bytes.len() > LIMIT as usize
        || &bytes[..8] != b"\x89PNG\r\n\x1a\n"
        || &bytes[12..16] != b"IHDR"
    {
        return Err("Invalid skin PNG".into());
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if width != 64 || !matches!(height, 32 | 64) {
        return Err("Unsupported official skin dimensions".into());
    }
    let image = eframe::icon_data::from_png_bytes(bytes)
        .map_err(|_| "Could not decode official skin PNG")?;
    if image.width != width || image.height != height {
        return Err("Skin dimensions changed during decoding".into());
    }
    let mut rgba = vec![0; 8 * 8 * 4];
    for y in 0..8_usize {
        for x in 0..8_usize {
            let base = ((y + 8) * 64 + x + 8) * 4;
            let hat = ((y + 8) * 64 + x + 40) * 4;
            let target = (y * 8 + x) * 4;
            let alpha = image.rgba[hat + 3] as u32;
            for c in 0..3 {
                rgba[target + c] = ((image.rgba[hat + c] as u32 * alpha
                    + image.rgba[base + c] as u32 * (255 - alpha))
                    / 255) as u8;
            }
            rgba[target + 3] = 255;
        }
    }
    Ok(Face { rgba })
}
