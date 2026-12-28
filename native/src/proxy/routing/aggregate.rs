//! 聚合模式在手工路由、虚拟档位和备用队列之前完成唯一一次选路。
use super::*;
use crate::aggregation::Catalog;

fn google_model(row: &Value) -> Value {
    json!({
        "name":format!("models/{}", s(row,"id")),
        "displayName":row["displayName"],
        "supportedGenerationMethods":["generateContent","streamGenerateContent","countTokens"]
    })
}

fn local_models(catalog: &Catalog, google: bool) -> Value {
    if google {
        return json!({"models":catalog.models.iter().map(google_model).collect::<Vec<_>>()});
    }
    let rows: Vec<_> = catalog
        .models
        .iter()
        .map(|row| {
            json!({"id":row["id"], "object":"model", "created":0, "owned_by":"phuket-switch",
            "type":"model", "display_name":row["displayName"],
            "description":format!("Phuket Switch 聚合 · {}",s(row,"displayName")),
            "created_at":"1970-01-01T00:00:00Z"})
        })
        .collect();
    json!({"object":"list","first_id":rows.first().map(|m| &m["id"]),
        "last_id":rows.last().map(|m| &m["id"]), "has_more":false, "data":rows})
}

impl Plan {
    pub(super) fn bind_aggregate(
        &mut self,
        catalog: &Catalog,
        primary: Option<usize>,
        body: &Value,
    ) -> Result<()> {
        let first = primary.ok_or_else(|| Error::conflict("聚合模式缺少当前供应商。"))?;
        let main = &self.all[first];
        if self.dsh && main["protocol"] != self.source {
            return Err(Error::bad("请求协议与 DeepSeek Harness 当前配置不匹配。"));
        }
        let path = self.route.as_str();
        if self.read_only() && matches!(path, "/v1/models" | "/v1beta/models") {
            self.local_catalog = Some(local_models(catalog, self.google));
            return Ok(());
        }
        if self.google {
            let invalid = || Error::bad("请使用聚合目录中的 Gemini 模型和受支持的文本接口。");
            let tail = path.strip_prefix("/v1beta/models/").ok_or_else(invalid)?;
            if tail.contains('/') || self.model.is_empty() {
                return Err(invalid());
            }
            if self.read_only() && !tail.contains(':') {
                let row = catalog
                    .models
                    .iter()
                    .find(|m| m["id"] == self.model)
                    .ok_or_else(invalid)?;
                self.local_catalog = Some(google_model(row));
                return Ok(());
            }
            if self.method != Method::POST
                || !matches!(
                    tail.split_once(':').map(|(_, v)| v),
                    Some("generateContent" | "streamGenerateContent" | "countTokens")
                )
            {
                return Err(invalid());
            }
        }
        let (index, real) = catalog.resolve(&self.all, &self.model)?;
        let p = &self.all[index];
        // 现有跨协议转换只覆盖 Responses 与 Messages，不能把聊天补全、
        // 压缩、Gemini 或第三方文件操作伪装成可转换请求。
        if p["protocol"] != self.source
            && !matches!(
                path,
                "/v1/responses" | "/v1/messages" | "/v1/messages/count_tokens"
            )
        {
            return Err(Error::bad("该模型不支持此接口，请选择同协议的聚合模型。"));
        }
        if self.dsh
            && self.source == OPENAI
            && (path == "/v1/chat/completions") != crate::configs::domestic(main)
        {
            return Err(Error::bad("请求接口与 DeepSeek Harness 当前配置不匹配。"));
        }
        if self.client == "codex"
            && (speed::ultra(p) || main["codexFastConfig"]["ultraFastProviderId"] == p["id"])
        {
            self.forced = Some("ultrafast");
        } else if s(body, "service_tier").eq_ignore_ascii_case("ultrafast") {
            return Err(Error::bad("请在聚合目录中明确选择 UltraFast 专属模型。"));
        }
        self.target = Some(real);
        self.candidates.push(index);
        Ok(())
    }

    pub(super) fn apply_aggregate(&self, body: &mut Value, real: &str) -> Result<()> {
        if self.google {
            // Gemini 的模型通常仅出现在 URL，计数请求也可能附带嵌套的原始请求。
            for path in [
                "/model",
                "/generateContentRequest/model",
                "/generate_content_request/model",
            ] {
                if let Some(slot) = body.pointer_mut(path) {
                    let original = slot.as_str().unwrap_or_default();
                    if original.strip_prefix("models/").unwrap_or(original) != self.model {
                        return Err(Error::bad("请求体与路径中的 Gemini 模型不一致。"));
                    }
                    *slot = if original.starts_with("models/") {
                        json!(format!("models/{real}"))
                    } else {
                        json!(real)
                    };
                }
            }
        } else {
            body["model"] = json!(real);
            if self.forced == Some("ultrafast") && self.gpt() {
                body["service_tier"] = json!("ultrafast");
            }
        }
        Ok(())
    }
}
