//! BA81 的令牌管理接口。列表和详情只处理掩码；只有通过业务校验后才读取密钥。
use super::catalog::{group_id, group_name};
use crate::cloud::{MAX_ID, Session, groups, id_number, keys::validate_target, malformed, views};
use crate::{Error, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[cfg(test)]
mod tests;

// 仍使用可无损通过 JSON 和界面传递的正整数，最高安全位区分两个站点的编号。
const NEW_API: i64 = 1 << 52;

pub(crate) fn key_id(raw: i64) -> Result<i64> {
    if !(1..NEW_API).contains(&raw) {
        return Err(malformed());
    }
    Ok(NEW_API + raw)
}

pub(crate) fn token_id(id: i64) -> Result<i64> {
    if !(NEW_API + 1..=MAX_ID).contains(&id) {
        return Err(Error::conflict("密钥编号与当前站点不符，请重新选择。"));
    }
    Ok(id - NEW_API)
}

pub(in crate::cloud) fn check_legacy_id(id: i64) -> Result<()> {
    if id >= NEW_API {
        return Err(Error::conflict("不能将新站的密钥编号用于旧站。"));
    }
    Ok(())
}

fn owner(session: &Session<'_>) -> Result<i64> {
    if !session.is_newapi() || !session.signed_in {
        return Err(Error::conflict("请使用当前新站账号重新选择密钥。"));
    }
    session.with_current(|v| {
        id_number(&v["account"]["id"]).map_err(|_| Error::conflict("无法确认当前登录账号。"))
    })
}

fn check_row(row: &Value, account: i64, expected: Option<i64>) -> Result<i64> {
    let id = row["id"].as_i64().ok_or_else(malformed)?;
    key_id(id)?;
    if row["user_id"] != account || account <= 0 || expected.is_some_and(|n| n != id) {
        return Err(Error::conflict("令牌编号或所属账号不一致，请刷新列表。"));
    }
    Ok(id)
}

// 空组实时继承用户组，既不是固定的 default，也不是可跨组路由的 auto。
async fn inherited(session: &Session<'_>) -> Result<String> {
    let me = session.panel("GET", "user/self", &Value::Null).await?;
    let name = me["group"].as_str().ok_or_else(malformed)?;
    if me["id"] != owner(session)? || group_id(name).is_err() {
        return Err(Error::conflict("无法核实密钥继承的账号分组。"));
    }
    Ok(name.to_owned())
}

#[derive(Clone, Deserialize, PartialEq)]
struct Token {
    id: i64,
    user_id: i64,
    name: String,
    key: String,
    group: String,
    status: i64,
    created_time: i64,
    accessed_time: i64,
    expired_time: i64,
    remain_quota: i64,
    used_quota: i64,
    unlimited_quota: bool,
    model_limits_enabled: bool,
    model_limits: String,
    allow_ips: Option<String>,
    allow_user_quota_query: bool,
    cross_group_retry: bool,
    auto_groups: Option<Vec<String>>,
}

fn timestamp(seconds: i64) -> Result<String> {
    DateTime::<Utc>::from_timestamp(seconds, 0)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
        .ok_or_else(malformed)
}

// BA81 的掩码仅保留原始值的首尾各四位，不信任上游发来的任意展示字符串。
fn display_key(value: &str) -> Option<String> {
    let raw = value.strip_prefix("sk-").unwrap_or(value);
    let (start, end) = raw.split_once("**********")?;
    (start.len() == 4
        && end.len() == 4
        && start
            .bytes()
            .chain(end.bytes())
            .all(|b| b.is_ascii_alphanumeric()))
    .then(|| format!("sk-{start}...{end}"))
}

fn display_name(name: &str) -> String {
    // 网站的原始令牌没有 sk- 前缀，通用脱敏器无法识别被误填到名称中的原始串。
    if name
        .as_bytes()
        .split(|b| !b.is_ascii_alphanumeric())
        .any(|s| s.len() >= 48)
    {
        return "[已隐藏]".to_owned();
    }
    crate::redact(name)
}

impl Token {
    fn parse(row: Value, account: i64, expected: Option<i64>) -> Result<Self> {
        check_row(&row, account, expected)?;
        // 区分未返回字段与明确的空值，不能用缺省值覆盖上游的限制。
        if row.get("allow_ips").is_none() || row.get("auto_groups").is_none() {
            return Err(malformed());
        }
        let mut token: Self = serde_json::from_value(row).map_err(|_| malformed())?;
        if token.used_quota < 0
            || token.used_quota > MAX_ID
            || !(-MAX_ID..=MAX_ID).contains(&token.remain_quota)
            || token.expired_time < -1
        {
            return Err(malformed());
        }
        if !token.group.is_empty() {
            group_id(&token.group)?;
        }
        let masked = display_key(&token.key);
        if masked.is_none() && !token.key.is_empty() && !token.key.bytes().all(|b| b == b'*') {
            return Err(Error::upstream("令牌接口未返回预期的脱敏数据。"));
        }
        token.key = masked.unwrap_or_else(|| "****".to_owned());
        Ok(token)
    }

    fn state(&self, now: i64) -> &'static str {
        match self.status {
            2 => "inactive",
            1 | 3 | 4 if self.expired_time != -1 && self.expired_time <= now => "expired",
            1 | 3 | 4 if !self.unlimited_quota && self.remain_quota <= 0 => "quota_exhausted",
            // 修改有效期或额度不会自动重置服务端的 3/4；仍须用户明确启用。
            3 | 4 => "inactive",
            1 => "active",
            _ => "unknown",
        }
    }

    fn group<'a>(&'a self, inherited: &'a str) -> &'a str {
        if self.group.is_empty() {
            inherited
        } else {
            &self.group
        }
    }

    fn view(&self, inherited: &str, unit: f64, now: i64) -> Result<Value> {
        let name = self.group(inherited);
        let group = group_id(name)?;
        let total = self.remain_quota + self.used_quota;
        // 界面使用上限，站点使用剩余。有限且上限为零时不能显示成“不限”。
        let limit = if self.unlimited_quota {
            Some(0.0)
        } else if total <= 0 {
            None
        } else {
            Some(points(total, unit)?)
        };
        let mut row = json!({
            "id":key_id(self.id)?, "user_id":self.user_id, "name":display_name(&self.name),
            "key_display":self.key, "group_id":group, "group":{"id":group,"name":name},
            "status":self.state(now), "quota":limit, "quota_used":points(self.used_quota, unit)?,
            "expires_at":(self.expired_time != -1).then(||timestamp(self.expired_time)).transpose()?,
            "created_at":(self.created_time > 0).then(||timestamp(self.created_time)).transpose()?
        });
        if self.accessed_time > self.created_time {
            row["last_used_at"] = json!(timestamp(self.accessed_time)?);
        }
        let mut view = views::key_view(&row, None);
        // 仅传分组模型筛选所需的名称，不带 IP 限制、自动分组清单或任何凭据。
        if let Some(models) = self.fixed_limits() {
            view["allowed_models"] = json!(models);
        }
        Ok(view)
    }

    fn fixed_limits(&self) -> Option<Vec<&str>> {
        self.model_limits_enabled.then(|| {
            self.model_limits
                .split(',')
                .filter(|name| {
                    super::catalog::valid_model(name)
                        && !(name.len() >= 48 && name.bytes().all(|b| b.is_ascii_alphanumeric()))
                })
                .collect()
        })
    }

    fn reusable(&self, now: i64) -> bool {
        // 未指定编号时不猜用户想用哪一把受限密钥。
        self.state(now) == "active"
            && self.key != "****"
            && !self.model_limits_enabled
            && self
                .allow_ips
                .as_deref()
                .is_none_or(|v| v.trim().is_empty())
            && self.auto_groups.as_ref().is_none_or(Vec::is_empty)
            && !self.cross_group_retry
    }
}

fn points(raw: i64, unit: f64) -> Result<f64> {
    let amount = raw as f64 / unit;
    if !(0..=MAX_ID).contains(&raw) || !unit.is_finite() || unit <= 0.0 || !amount.is_finite() {
        return Err(malformed());
    }
    Ok(amount)
}

async fn detail(session: &Session<'_>, id: i64) -> Result<Token> {
    let raw = token_id(id)?;
    let expected = owner(session)?;
    let row = session
        .panel("GET", &format!("token/{raw}"), &Value::Null)
        .await?;
    if expected != owner(session)? {
        return Err(Error::conflict("登录账号已变更，请刷新密钥列表。"));
    }
    Token::parse(row, expected, Some(raw))
}

fn parse_page(mut data: Value, account: i64, page: i64, size: i64) -> Result<(Vec<Token>, i64)> {
    let total = data["total"]
        .as_i64()
        .filter(|n| (0..=MAX_ID).contains(n))
        .ok_or_else(malformed)?;
    if data["page"] != page || data["page_size"] != size {
        return Err(malformed());
    }
    let Value::Array(items) = data["items"].take() else {
        return Err(malformed());
    };
    if items.len() as i64 != (total - (page - 1) * size).clamp(0, size) {
        return Err(Error::conflict("令牌分页不完整，请刷新列表。"));
    }
    let items = items
        .into_iter()
        .map(|row| Token::parse(row, account, None))
        .collect::<Result<Vec<_>>>()?;
    if items.windows(2).any(|w| w[0].id <= w[1].id) {
        return Err(Error::conflict("令牌分页重复或顺序异常，请刷新列表。"));
    }
    Ok((items, total))
}

async fn batch(session: &Session<'_>, page: i64, size: i64) -> Result<(Vec<Token>, i64)> {
    let data = session
        .panel("GET", "token/", &json!({"p":page,"page_size":size}))
        .await?;
    parse_page(data, owner(session)?, page, size)
}

pub(in crate::cloud) async fn list(session: &Session<'_>, page: i64, size: i64) -> Result<Value> {
    let unit = session.quota_unit()?;
    let (items, total) = batch(session, page, size).await?;
    let user_group = if items.iter().any(|t| t.group.is_empty()) {
        inherited(session).await?
    } else {
        String::new()
    };
    let now = Utc::now().timestamp();
    let items = items
        .iter()
        .map(|t| t.view(&user_group, unit, now))
        .collect::<Result<Vec<_>>>()?;
    session.check()?;
    Ok(json!({"items":items,"page":page,"pageSize":size,"total":total}))
}

// 快照必须完整、严格按编号降序且总数不变。只保留调用方需要的编号或候选项。
async fn scan(session: &Session<'_>, mut visit: impl FnMut(Token) -> Result<()>) -> Result<()> {
    let account = owner(session)?;
    let mut expected = None;
    let mut upper = NEW_API;
    for page in 1..=10_000 {
        let (tokens, total) = batch(session, page, 100).await?;
        if expected.is_some_and(|n| n != total)
            || tokens
                .first()
                .is_some_and(|t| t.id >= upper || t.user_id != account)
        {
            return Err(Error::conflict(
                "密钥列表在读取期间发生变化，请刷新后核对。",
            ));
        }
        expected = Some(total);
        for token in tokens {
            upper = token.id;
            visit(token)?;
        }
        if page * 100 >= total {
            return Ok(());
        }
    }
    Err(Error::conflict("密钥列表过大，无法安全核实全部编号。"))
}

// 自选自动分组并不等同于站点的全局自动分组，也不能拿第一项代替整个组。
async fn restrictions(session: &Session<'_>, token: &Token) -> Result<Option<Vec<String>>> {
    let mut models = token.fixed_limits().map(|limits| {
        limits
            .into_iter()
            .map(str::to_owned)
            .collect::<HashSet<_>>()
    });
    if let Some(selected) = token.auto_groups.as_ref().filter(|v| !v.is_empty()) {
        if token.group != "auto" {
            return Err(malformed());
        }
        let rules = session
            .panel("GET", "token/auto-groups", &Value::Null)
            .await?;
        let max = rules["max_count"].as_u64().ok_or_else(malformed)?;
        if selected.len() as u64 > max {
            return Err(Error::conflict("自动分组超过当前上限，请先在网站核对。"));
        }
        let mut permitted = HashSet::new();
        for name in selected {
            group_id(name)?;
            if matches!(name.as_str(), "auto" | "all") {
                return Err(malformed());
            }
            let rows = session
                .panel("GET", "user/models", &json!({"group":name}))
                .await?;
            for value in rows.as_array().ok_or_else(malformed)? {
                let name = value
                    .as_str()
                    .filter(|v| groups::valid_model(v))
                    .ok_or_else(malformed)?;
                permitted.insert(name.to_owned());
            }
        }
        if let Some(limits) = &models {
            permitted.retain(|v| limits.contains(v));
        }
        models = Some(permitted);
    }
    if models.as_ref().is_some_and(HashSet::is_empty) {
        return Err(Error::conflict(
            "该密钥的模型限制或自动分组未允许任何可用模型。",
        ));
    }
    Ok(models.map(|set| {
        let mut names: Vec<_> = set.into_iter().collect();
        names.sort();
        names
    }))
}

pub(in crate::cloud) struct Checked {
    pub(in crate::cloud) item: Value,
    token: Token,
}

pub(in crate::cloud) async fn checked(session: &Session<'_>, id: i64) -> Result<Checked> {
    check_token(session, detail(session, id).await?).await
}

async fn check_token(session: &Session<'_>, token: Token) -> Result<Checked> {
    if token.state(Utc::now().timestamp()) != "active" || token.key == "****" {
        return Err(Error::conflict(
            "密钥已停用、失效、额度耗尽或无法核实掩码。",
        ));
    }
    let user_group = if token.group.is_empty() {
        inherited(session).await?
    } else {
        String::new()
    };
    let group = token.group(&user_group);
    if group_name(session, group_id(group)?).await? != group {
        return Err(Error::conflict("密钥分组与账号可用分组不一致。"));
    }
    let mut item = token.view(&user_group, session.quota_unit()?, Utc::now().timestamp())?;
    if let Some(names) = restrictions(session, &token).await? {
        item["allowed_models"] = json!(names);
    }
    Ok(Checked { item, token })
}

/// 工作台加载可选模型时仅检查元数据，不能调用查看密钥的接口。
pub(crate) async fn inspect(session: &Session<'_>, id: i64) -> Result<Value> {
    Ok(checked(session, id).await?.item)
}

/// 只有在线步骤成功且选中同站直连时才取明文。工作台调用本身会更新额度和访问时间，
/// 因此在这里重新核对归属、掩码和模型授权，不依赖调用前的用量快照。
pub(crate) async fn diagnostic_key(
    session: &Session<'_>,
    previous: &Value,
    group: &Value,
    model: &str,
) -> Result<zeroize::Zeroizing<String>> {
    session.require_dashboard()?;
    let grant = checked(session, id_number(&previous["id"])?).await?;
    if ["user_id", "group_id", "key_display"]
        .iter()
        .any(|k| grant.item[*k] != previous[*k])
    {
        return Err(Error::conflict("密钥或所属分组已变化，请重新检测。"));
    }
    models_for(group, &grant.item, Some(model))?;
    let mut value = grant.open(session).await?;
    let Value::String(key) = value["key"].take() else {
        return Err(malformed());
    };
    Ok(zeroize::Zeroizing::new(key))
}

pub(crate) fn models_for(
    group: &Value,
    item: &Value,
    selected: Option<&str>,
) -> Result<Vec<String>> {
    if group["id"] != item["group_id"]
        || group["name"] != item["group"]["name"]
        || group["status"] != "active"
        || group["operating_access"]["allowed"] == false
        || item["status"] != "active"
    {
        return Err(Error::conflict("分组与密钥不匹配或不可用。"));
    }
    let mut models = groups::allowed_models(group);
    if let Some(limits) = item.get("allowed_models") {
        let limits = limits.as_array().ok_or_else(malformed)?;
        models.retain(|name| limits.iter().any(|v| v == name.as_str()));
        if models.is_empty() {
            return Err(Error::conflict("分组与令牌的可用模型没有交集。"));
        }
    }
    if selected.is_some_and(|name| !models.iter().any(|m| m == name)) {
        return Err(Error::bad("所选模型不在该密钥和分组的可用范围内。"));
    }
    Ok(models)
}

fn canonical_key(value: &Value, display: &str) -> Result<String> {
    let key = value["key"].as_str().ok_or_else(malformed)?;
    let raw = key.strip_prefix("sk-").unwrap_or(key);
    // BA81 GenerateKey 生成 48 位字母数字串。排除隐藏值、掩码、重复前缀以及附加通道后缀。
    if raw.len() != 48 || !raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(Error::conflict("上游没有返回可用的完整密钥。"));
    }
    let key = format!("sk-{raw}");
    if crate::mask(&key) != display {
        return Err(Error::conflict("密钥与已核实的掩码不一致，未使用该密钥。"));
    }
    Ok(key)
}

impl Checked {
    pub(in crate::cloud) async fn open(self, session: &Session<'_>) -> Result<Value> {
        let Self { token, mut item } = self;
        let id = key_id(token.id)?;
        // 校验期间可能发生换号、额度变化、改组或停用，先复核，再执行唯一一次查看。
        if token != detail(session, id).await?
            || token.state(Utc::now().timestamp()) != "active"
            || (token.group.is_empty() && item["group"]["name"] != inherited(session).await?)
        {
            return Err(Error::conflict("密钥或继承分组已变化，请刷新后重新选择。"));
        }
        let value = session
            .panel("POST", &format!("token/{}/key", token.id), &Value::Null)
            .await?;
        let key = canonical_key(&value, &token.key)?;
        views::hide_echo(&mut item, &key);
        views::hide_echo(&mut item, &key[3..]);
        session.with_current(|v| {
            if v["account"]["id"] != token.user_id
                || token.state(Utc::now().timestamp()) != "active"
            {
                return Err(Error::conflict("账号或密钥状态发生变化，未使用该密钥。"));
            }
            Ok(json!({"item":item,"key":key}))
        })
    }
}

async fn reuse(session: &Session<'_>, group: &str) -> Result<Token> {
    let user_group = inherited(session).await?;
    let now = Utc::now().timestamp();
    let mut candidate = None;
    scan(session, |token| {
        if token.group(&user_group) == group
            && token.reusable(now)
            && candidate.replace(token).is_some()
        {
            return Err(Error::conflict(
                "分组中有多把可用密钥，请明确选择其中一把。",
            ));
        }
        Ok(())
    })
    .await?;
    candidate.ok_or_else(|| Error::conflict("没有可自动复用的同组密钥，请手动选择或明确新建。"))
}

pub(in crate::cloud) async fn resolve(
    session: &Session<'_>,
    gid: i64,
    id: Option<i64>,
    new_name: Option<&str>,
    params: &Value,
    app: Option<&str>,
    protocol: Option<&str>,
) -> Result<Value> {
    if let Some(id) = id {
        token_id(id)?;
    }
    let group = super::catalog::group(session, gid).await?;
    validate_target(&group, app, protocol)?;
    let name = group["name"].as_str().ok_or_else(malformed)?;
    if group_id(name)? != gid
        || group["status"] != "active"
        || params["phuketGroupName"]
            .as_str()
            .is_some_and(|selected| selected != name)
    {
        return Err(Error::conflict("所选分组已变化或不可用，请刷新分组目录。"));
    }
    let model = params["model"].as_str();
    if let Some(new_name) = new_name {
        if !session.with_current(|v| Ok(groups::can_create(&group, &v["account"])))?
            || model.is_some_and(|m| !groups::allowed_models(&group).iter().any(|v| v == m))
        {
            return Err(Error::bad("当前账号或所选模型不支持在此分组新建密钥。"));
        }
        return issue(session, &json!({"name":new_name,"group_id":gid})).await;
    }
    let grant = match id {
        Some(id) => checked(session, id).await?,
        None => check_token(session, reuse(session, name).await?).await?,
    };
    let models = models_for(&group, &grant.item, model)?;
    if grant.item.get("allowed_models").is_some() {
        let denied = |value: &Value| !models.iter().any(|m| value == m.as_str());
        if params["availableModels"]
            .as_array()
            .is_some_and(|a| a.iter().any(denied))
            || params["claudeModelMap"]
                .as_object()
                .is_some_and(|a| a.values().any(denied))
            || (model.is_none()
                && params.get("availableModels").is_none()
                && models.len() != groups::allowed_models(&group).len())
        {
            return Err(Error::bad(
                "分组模型超过密钥授权范围，请从“我的密钥”导入以收窄模型列表。",
            ));
        }
    }
    grant.open(session).await
}

// BA81 没有“仅改名称/额度”接口，也不返回新令牌编号。串行化本进程的写操作，
// 跨客户端的变更仍要靠写前复核、分页差集和写后回包核对，不补发写请求。
static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn valid_name(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 50 && !s.chars().any(char::is_control))
        .ok_or_else(|| Error::bad("新站密钥名称不能为空或超过 50 个 UTF-8 字节。"))
}

fn expiration(value: &Value, now: i64) -> Result<i64> {
    if value.is_null() {
        return Ok(-1);
    }
    DateTime::parse_from_rfc3339(value.as_str().unwrap_or_default())
        .ok()
        .filter(|v| v.timestamp_subsec_nanos() == 0 && v.timestamp() > now)
        .map(|v| v.timestamp())
        .ok_or_else(|| Error::bad("密钥到期时间应晚于当前时间，精确到秒。"))
}

fn remaining(amount: f64, used: i64, unit: f64) -> Result<(i64, bool)> {
    if amount == 0.0 {
        return Ok((0, true));
    }
    let value = amount * unit;
    let rounded = value.round();
    if !amount.is_finite()
        || amount <= 0.0
        || amount > 1_000_000_000.0
        || !value.is_finite()
        || rounded < 1.0
        || rounded > MAX_ID as f64
        || (value - rounded).abs() > (value * f64::EPSILON * 2.0).min(0.0001)
    {
        return Err(Error::bad("额度超出新站范围或无法精确换算，请调整额度。"));
    }
    let left = rounded as i64 - used;
    if left < 0 {
        return Err(Error::bad("密钥额度上限不能低于已用额度。"));
    }
    Ok((left, false))
}

fn creation(body: &Value, name: &str, unit: f64, now: i64) -> Result<Value> {
    let amount = match body.get("quota") {
        None => 0.0,
        Some(v) => v.as_f64().ok_or_else(malformed)?,
    };
    let (left, unlimited) = remaining(amount, 0, unit)?;
    Ok(json!({
        "name":valid_name(&body["name"])?, "group":name,
        "remain_quota":left, "unlimited_quota":unlimited,
        "expired_time":expiration(&body["expires_at"], now)?,
        "model_limits_enabled":false, "model_limits":"", "allow_ips":"",
        "cross_group_retry":false, "allow_user_quota_query":false
    }))
}

fn uncertain() -> Error {
    Error::conflict("无法唯一确认新建密钥或读取结果，请先刷新列表核对，不要重复创建。")
}

fn matches_creation(token: &Token, body: &Value) -> bool {
    body["name"] == token.name
        && body["group"] == token.group
        && body["remain_quota"] == token.remain_quota
        && body["unlimited_quota"] == token.unlimited_quota
        && body["expired_time"] == token.expired_time
        && body["allow_user_quota_query"] == token.allow_user_quota_query
        && !token.model_limits_enabled
        && token.model_limits.is_empty()
        && token.allow_ips.as_deref().is_none_or(str::is_empty)
        && !token.cross_group_retry
        && token.auto_groups.as_ref().is_none_or(Vec::is_empty)
        && token.used_quota == 0
        && token.status == 1
}

#[derive(Default)]
struct Difference {
    previous: HashSet<i64>,
    new: Option<Token>,
}

impl Difference {
    fn observe(&mut self, token: Token) -> Result<()> {
        if !self.previous.remove(&token.id) && self.new.replace(token).is_some() {
            return Err(uncertain());
        }
        Ok(())
    }

    fn unique(self, body: &Value) -> Result<Token> {
        self.new
            .filter(|v| self.previous.is_empty() && matches_creation(v, body))
            .ok_or_else(uncertain)
    }
}

pub(in crate::cloud) async fn issue(session: &Session<'_>, body: &Value) -> Result<Value> {
    let _write = WRITES.lock().await;
    let unit = session.quota_unit()?;
    let account = owner(session)?;
    let gid = id_number(&body["group_id"])?;
    let name = group_name(session, gid).await?;
    if group_id(&name)? != gid {
        return Err(Error::conflict("所选分组已变化，请刷新后重新选择。"));
    }
    let request = creation(body, &name, unit, Utc::now().timestamp())?;
    let mut difference = Difference::default();
    scan(session, |token| {
        difference.previous.insert(token.id);
        Ok(())
    })
    .await?;
    if request["expired_time"]
        .as_i64()
        .is_some_and(|at| at != -1 && at <= Utc::now().timestamp())
    {
        return Err(Error::bad("密钥到期时间已过，未创建密钥。"));
    }
    if account != owner(session)? {
        return Err(Error::conflict("登录账号已变更，未提交新建请求。"));
    }
    session
        .panel("POST", "token/", &request)
        .await
        .map_err(|e| {
            if e.status >= 500 || e.status == 408 {
                uncertain()
            } else {
                e
            }
        })?;
    // 服务端仅返回 success。不能取列表第一项、复用同名旧令牌或在结果不明时再建一把。
    async {
        scan(session, |token| difference.observe(token)).await?;
        let token = difference.unique(&request)?;
        if token.user_id != account {
            return Err(uncertain());
        }
        check_token(session, token).await?.open(session).await
    }
    .await
    .map_err(|e| match e.status {
        401 | 403 | 423 => e,
        _ => uncertain(),
    })
}

fn change(
    token: &mut Token,
    patch: &Value,
    target: Option<&str>,
    inherited: &str,
    unit: f64,
    now: i64,
) -> Result<(&'static str, Value)> {
    if patch.as_object().is_none_or(|v| v.is_empty()) {
        return Err(Error::bad("请选择需要修改的密钥字段。"));
    }
    if !(1..=4).contains(&token.status) {
        return Err(Error::conflict("无法核实原密钥状态，未提交修改。"));
    }
    if let Some(status) = patch.get("status") {
        if patch.as_object().is_none_or(|v| v.len() != 1) {
            return Err(Error::bad("启停操作必须与编辑密钥分开提交。"));
        }
        token.status = match status.as_str() {
            Some("active") => 1,
            Some("inactive") => 2,
            _ => return Err(Error::bad("请选择启用或停用密钥。")),
        };
        if token.status == 1 && token.state(now) != "active" {
            return Err(Error::bad("请先调整已过期或已耗尽密钥的有效期和额度。"));
        }
        return Ok((
            "token/?status_only=true",
            json!({"id":token.id,"status":token.status}),
        ));
    }
    if let Some(name) = patch.get("name")
        && *name != display_name(&token.name)
    {
        token.name = valid_name(name)?.to_owned();
    }
    if let Some(name) = target
        && token.group(inherited) != name
    {
        if token.group == "auto" {
            return Err(Error::conflict(
                "切换分组会清除自动分组设置，请在网站确认后修改。",
            ));
        }
        token.group = name.to_owned();
    }
    if token.group != "auto" && (token.cross_group_retry || token.auto_groups.is_some()) {
        return Err(Error::conflict(
            "自动分组设置与当前分组不一致，请在网站核对。",
        ));
    }
    if let Some(expires) = patch.get("expires_at") {
        token.expired_time = expiration(expires, now)?;
    }
    if let Some(quota) = patch.get("quota") {
        let amount = quota.as_f64().ok_or_else(malformed)?;
        if amount == 0.0 && !token.unlimited_quota && token.remain_quota + token.used_quota <= 0 {
            return Err(Error::bad(
                "原额度为有限零值，请指定正数上限或在网站确认取消限制。",
            ));
        }
        let unchanged = if token.unlimited_quota {
            amount == 0.0
        } else {
            token.remain_quota >= 0
                && amount == points(token.remain_quota + token.used_quota, unit)?
        };
        if !unchanged {
            (token.remain_quota, token.unlimited_quota) =
                remaining(amount, token.used_quota, unit)?;
        }
    }
    // 只发送 BA81 全量更新会覆写的字段。auto_groups 和 allow_user_quota_query
    // 由服务端在缺省时保留原值，尤其不能把省略的自动分组解释为空白名单。
    Ok((
        "token/",
        json!({
            "id":token.id, "name":token.name, "group":token.group,
            "expired_time":token.expired_time, "remain_quota":token.remain_quota,
            "unlimited_quota":token.unlimited_quota, "model_limits_enabled":token.model_limits_enabled,
            "model_limits":token.model_limits, "allow_ips":token.allow_ips,
            "cross_group_retry":token.cross_group_retry
        }),
    ))
}

pub(in crate::cloud) async fn update(
    session: &Session<'_>,
    id: i64,
    patch: &Value,
) -> Result<Value> {
    let raw = token_id(id)?;
    let _write = WRITES.lock().await;
    let unit = session.quota_unit()?;
    let target = match patch.get("group_id") {
        Some(v) => {
            let gid = id_number(v)?;
            let name = group_name(session, gid).await?;
            if group_id(&name)? != gid {
                return Err(malformed());
            }
            Some(name)
        }
        None => None,
    };
    let original = detail(session, id).await?;
    let mut token = original.clone();
    let user_group = if token.group.is_empty() {
        inherited(session).await?
    } else {
        String::new()
    };
    if patch["status"] == "active" {
        let name = token.group(&user_group);
        if group_name(session, group_id(name)?).await? != name {
            return Err(Error::conflict("密钥所属分组已不可用。"));
        }
    }
    let (route, request) = change(
        &mut token,
        patch,
        target.as_deref(),
        &user_group,
        unit,
        Utc::now().timestamp(),
    )?;
    // 全量更新没有版本号。复核编辑期间是否发生扣费、改组或权限变更。
    if route == "token/" && detail(session, id).await? != original {
        return Err(Error::conflict(
            "密钥限制或用量已变化，未提交修改，请刷新后再试。",
        ));
    }
    let row = session.panel("PUT", route, &request).await?;
    let saved = Token::parse(row, owner(session)?, Some(raw))?;
    if saved != token {
        return Err(Error::conflict(
            "密钥状态或使用量已变化，请刷新列表核实修改结果。",
        ));
    }
    saved.view(&user_group, unit, Utc::now().timestamp())
}

pub(in crate::cloud) async fn delete(session: &Session<'_>, id: i64) -> Result<Value> {
    let raw = token_id(id)?;
    let _write = WRITES.lock().await;
    let route = format!("token/{raw}");
    let row = session.panel("GET", &route, &Value::Null).await?;
    check_row(&row, owner(session)?, Some(raw))?;
    session.panel("DELETE", &route, &Value::Null).await?;
    Ok(Value::Null)
}
