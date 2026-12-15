//! Write-ahead login transaction.
//!
//! A credential submission must persist `submission_pending` and pass the
//! legacy-conflict check before any bytes reach the portal. This module owns
//! that ordering so callers cannot bypass it.

use std::time::Instant;

use crate::net::HttpTransport;
use crate::policy::RecoveryPolicy;
use crate::portal::{self, AuthTrace, Credentials, LoginOutcome};
use crate::store::Store;
use veyrix_proto::{LogEventFields, LogEventKind, LogTopic};

pub(crate) type LegacyChecker = Box<dyn Fn() -> Option<String> + Send>;

pub(crate) struct LoginTransaction<'a> {
    store: &'a Store,
    policy: &'a mut RecoveryPolicy,
    legacy_checker: &'a LegacyChecker,
    submitted: bool,
}

impl<'a> LoginTransaction<'a> {
    pub(crate) fn new(
        store: &'a Store,
        policy: &'a mut RecoveryPolicy,
        legacy_checker: &'a LegacyChecker,
    ) -> Self {
        Self {
            store,
            policy,
            legacy_checker,
            submitted: false,
        }
    }

    pub(crate) fn execute(
        self,
        http: &dyn HttpTransport,
        portal_origin: &str,
        creds: &Credentials,
        trace: &mut AuthTrace,
    ) -> (LoginOutcome, bool) {
        let Self {
            store,
            policy,
            legacy_checker,
            mut submitted,
        } = self;
        let outcome = portal::login_with_pre_submit(http, portal_origin, creds, trace, || {
            // 写前持久化（Write-Ahead）：凭据发出前必须先可靠落盘 submission_pending = true。
            let pre_state = policy.prepare_pending_submission();
            if let Err(err) = store.save_guard_state(&pre_state) {
                let msg = format!("凭据发送前写入守卫状态失败，已安全暂停并中止发包：{err:#}");
                store.append_structured_log(
                    "ERROR",
                    &msg,
                    LogEventFields {
                        kind: LogEventKind::Pause,
                        topics: vec![LogTopic::Pause],
                        fault: true,
                        ..Default::default()
                    },
                );
                policy.pause_with_reason(msg.clone());
                return Err(msg);
            }
            policy.commit_pending_submission(Instant::now());
            if let Some(conflict) = legacy_checker() {
                let msg = format!("发包前检测到旧版冲突：{conflict}");
                policy.pause_with_reason(&msg);
                store.append_structured_log(
                    "ERROR",
                    &msg,
                    LogEventFields {
                        kind: LogEventKind::Pause,
                        topics: vec![LogTopic::Pause],
                        fault: true,
                        ..Default::default()
                    },
                );
                return Err(msg);
            }
            submitted = true;
            Ok(())
        });
        (outcome, submitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{HttpResponse, TransportError};
    use crate::policy::PersistedGuardState;
    use crate::portal::PORTAL_ORIGIN;
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };

    type ScriptFn = Box<dyn Fn(&str) -> Result<HttpResponse, TransportError> + Send + Sync>;
    struct ScriptedHttp(ScriptFn);

    impl HttpTransport for ScriptedHttp {
        fn get(
            &self,
            url: &str,
            _timeout: std::time::Duration,
        ) -> Result<HttpResponse, TransportError> {
            (self.0)(url)
        }
    }

    fn ok_json(body: &str) -> Result<HttpResponse, TransportError> {
        Ok(HttpResponse {
            status: 200,
            headers: vec![],
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn legacy_conflict_aborts_before_any_credential_request_is_sent() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("veyrix-login-conflict-{stamp}"));
        let store = Store::at(&root);
        store.ensure_dirs().unwrap();

        let login_calls = Arc::new(AtomicU32::new(0));
        let calls = Arc::clone(&login_calls);
        let http = ScriptedHttp(Box::new(move |url| {
            if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"});"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![(
                        "Location".into(),
                        "https://login.csust.edu.cn/?wlanuserip=10.10.20.30&wlanacip=10.0.0.1&wlanacname=AC01&wlanusermac=aabbccddeeff".into(),
                    )],
                    body: vec![],
                })
            } else if url.contains("/loadConfig") {
                ok_json(
                    r#"dr1001({"result":1,"data":{"en_md5":0,"password_cut":"0","enable_r3":0}})"#,
                )
            } else if url.contains("/eportal/portal/login") {
                calls.fetch_add(1, Ordering::SeqCst);
                ok_json(r#"dr1003({"result":"1"})"#)
            } else {
                panic!("unexpected url {url}");
            }
        }));

        let mut policy = RecoveryPolicy::new(&PersistedGuardState::default(), Instant::now());
        let checker: LegacyChecker = Box::new(|| Some("AutoNet 正在运行".to_string()));
        let creds = Credentials {
            username: "20230001".into(),
            password: "secret".into(),
        };
        let mut trace = AuthTrace::default();
        let (outcome, submitted) = LoginTransaction::new(&store, &mut policy, &checker).execute(
            &http,
            PORTAL_ORIGIN,
            &creds,
            &mut trace,
        );

        assert!(matches!(outcome, LoginOutcome::PreSubmitAborted(_)));
        assert!(!submitted, "冲突中止必须报告未提交");
        assert!(policy.is_paused(), "冲突必须安全暂停");
        assert_eq!(
            login_calls.load(Ordering::SeqCst),
            0,
            "旧服务冲突时绝不得向门户发送凭据请求"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
