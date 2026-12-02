use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

fn machine() -> Machine {
    Machine {
        namespace: "dev".into(),
        name: "box".into(),
        uid: "1234".into(),
        generation: 3,
    }
}

fn key_line() -> String {
    Identity::from_seed(&[5; 64]).public().to_line("me@laptop")
}

#[test]
fn a_machine_gets_a_pod_a_volume_and_a_service() {
    let spec: MachineSpec = serde_json::from_value(json!({
        "authorizedKeys": [key_line(), format!("vm-only {}", key_line())],
        "server": {"offer_host": true, "detached_secs": 0},
        "service": {"type": "LoadBalancer", "port": 2222},
        "env": [{"name": "TZ", "value": "UTC"}],
    }))
    .unwrap();
    let d = desired(&machine(), &spec, "img:1").unwrap();
    let authorized = d.config_map["data"]["authorized_keys"].as_str().unwrap();
    assert_eq!(authorized.lines().count(), 2);
    assert!(
        d.config_map["data"]["server.json"]
            .as_str()
            .unwrap()
            .contains("\"detached_secs\": 0")
    );
    assert_eq!(
        d.config_map["metadata"]["ownerReferences"][0]["uid"],
        "1234"
    );

    // The volume outlives the machine by default.
    assert!(d.volume["metadata"]["ownerReferences"].is_null());
    assert_eq!(d.volume["spec"]["resources"]["requests"]["storage"], "10Gi");

    assert_eq!(d.service["spec"]["type"], "LoadBalancer");
    assert_eq!(d.service["spec"]["ports"][0]["port"], 2222);
    assert_eq!(
        d.service["spec"]["selector"]["app.kubernetes.io/instance"],
        "box"
    );

    let pod = &d.stateful_set["spec"]["template"]["spec"];
    let container = &pod["containers"][0];
    assert_eq!(container["image"], "img:1");
    assert_eq!(
        container["args"],
        json!([
            "serve",
            "--config-dir",
            CONFIG_DIR,
            "--server-dir",
            SERVER_DIR
        ])
    );
    assert_eq!(container["env"][1]["name"], "TZ");
    assert_eq!(pod["securityContext"]["runAsUser"], USER_ID);
    // Its own user namespace and an unmasked /proc, so bubblewrap works.
    assert_eq!(pod["hostUsers"], false);
    assert_eq!(container["securityContext"]["procMount"], "Unmasked");
    assert_eq!(
        pod["volumes"][0]["persistentVolumeClaim"]["claimName"],
        "box-home"
    );
    assert_eq!(d.stateful_set["spec"]["replicas"], 1);
}

#[test]
fn nodes_are_picked_by_selector_taint_architecture_and_runtime() {
    let spec: MachineSpec = serde_json::from_value(json!({
        "nodeSelector": {"disk": "ssd"},
        "tolerations": [{"key": "dedicated", "operator": "Equal", "value": "dev", "effect": "NoSchedule"}],
        "architectures": ["arm64"],
        "affinity": {"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
            {"matchExpressions": [{"key": "zone", "operator": "In", "values": ["a"]}]},
            {"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["n1"]}]},
        ]}}},
        "runtimeClassName": "gvisor",
        "priorityClassName": "low",
    }))
    .unwrap();
    let d = desired(&machine(), &spec, "img").unwrap();
    let pod = &d.stateful_set["spec"]["template"]["spec"];
    assert_eq!(pod["nodeSelector"]["disk"], "ssd");
    assert_eq!(pod["tolerations"][0]["key"], "dedicated");
    assert_eq!(pod["runtimeClassName"], "gvisor");
    assert_eq!(pod["priorityClassName"], "low");
    let terms = &pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
        ["nodeSelectorTerms"];
    let arch = json!({"key": "kubernetes.io/arch", "operator": "In", "values": ["arm64"]});
    // Terms are ORed, so every one carries the architecture.
    assert_eq!(terms[0]["matchExpressions"][1], arch);
    assert_eq!(terms[1]["matchExpressions"][0], arch);
    assert_eq!(terms[1]["matchFields"][0]["key"], "metadata.name");

    let only_arch: MachineSpec =
        serde_json::from_value(json!({"architectures": ["amd64", "arm64"]})).unwrap();
    let d = desired(&machine(), &only_arch, "img").unwrap();
    let terms = &d.stateful_set["spec"]["template"]["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
        ["nodeSelectorTerms"];
    assert_eq!(terms.as_array().unwrap().len(), 1);
    assert_eq!(
        terms[0]["matchExpressions"][0]["values"],
        json!(["amd64", "arm64"])
    );

    let plain = desired(&machine(), &MachineSpec::default(), "img").unwrap();
    assert!(plain.stateful_set["spec"]["template"]["spec"]["affinity"].is_null());
}

#[test]
fn host_users_turn_the_user_namespace_off() {
    let spec: MachineSpec =
        serde_json::from_value(json!({"hostUsers": true, "suspend": true})).unwrap();
    let d = desired(&machine(), &spec, "img").unwrap();
    let pod = &d.stateful_set["spec"]["template"]["spec"];
    assert!(pod["hostUsers"].is_null());
    assert!(pod["containers"][0]["securityContext"]["procMount"].is_null());
    assert_eq!(d.stateful_set["spec"]["replicas"], 0);
}

#[test]
fn a_server_json_change_restarts_the_pod_but_a_key_change_does_not() {
    let hash = |spec: serde_json::Value| {
        let spec: MachineSpec = serde_json::from_value(spec).unwrap();
        let d = desired(&machine(), &spec, "img").unwrap();
        d.stateful_set["spec"]["template"]["metadata"]["annotations"][CONFIG_ANNOTATION].clone()
    };
    let base = hash(json!({"authorizedKeys": [key_line()]}));
    assert_eq!(base, hash(json!({"authorizedKeys": []})));
    assert_ne!(base, hash(json!({"server": {"offer_host": false}})));
}

#[test]
fn wrong_specs_are_refused_with_a_reason() {
    let refused = |spec: serde_json::Value| {
        let spec: MachineSpec = serde_json::from_value(spec).unwrap();
        desired(&machine(), &spec, "img").unwrap_err()
    };
    assert!(
        refused(json!({"authorizedKeys": ["ssh-ed25519 AAAA"]})).starts_with("authorizedKeys[0]")
    );
    assert!(
        refused(json!({"authorizedKeys": [format!("bogus {}", key_line())]}))
            .starts_with("authorizedKeys[0]")
    );
    assert!(refused(json!({"server": {"offer_hots": true}})).starts_with("server:"));
    assert!(refused(json!({"service": {"type": "ExternalName"}})).contains("ExternalName"));
}

#[test]
fn the_address_follows_the_service_type() {
    let m = machine();
    let cluster = json!({"spec": {"type": "ClusterIP", "ports": [{"port": 7722}]}});
    assert_eq!(address(&m, &cluster).as_deref(), Some("box.dev.svc:7722"));
    let pending = json!({"spec": {"type": "LoadBalancer", "ports": [{"port": 7722}]}});
    assert_eq!(address(&m, &pending), None);
    let v6 = json!({
        "spec": {"type": "LoadBalancer", "ports": [{"port": 7722}]},
        "status": {"loadBalancer": {"ingress": [{"ip": "2001:db8::1"}]}},
    });
    assert_eq!(address(&m, &v6).as_deref(), Some("[2001:db8::1]:7722"));
}

/// A tiny API server: objects by path. GET reads, POST creates under the
/// collection, PATCH stores the body as the object, and the StatefulSet
/// reports a ready pod.
struct FakeApi {
    objects: Arc<Mutex<HashMap<String, serde_json::Value>>>,
    requests: Arc<Mutex<Vec<String>>>,
    url: String,
}

fn fake_api() -> FakeApi {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let objects: Arc<Mutex<HashMap<String, serde_json::Value>>> = Arc::default();
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let (store, log) = (objects.clone(), requests.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut words = first.split_whitespace();
            let method = words.next().unwrap().to_owned();
            let target = words.next().unwrap().to_owned();
            let path = target.split('?').next().unwrap().to_owned();
            log.lock().unwrap().push(format!("{method} {path}"));
            let mut objects = store.lock().unwrap();
            let (status, reply) = match method.as_str() {
                "GET" => match objects.get(&path) {
                    Some(object) => (200, object.clone()),
                    None => (404, json!({"message": "not found"})),
                },
                "POST" => {
                    let object: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    let name = object["metadata"]["name"].as_str().unwrap();
                    objects.insert(format!("{path}/{name}"), object.clone());
                    (201, object)
                }
                _ => {
                    let mut object: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    if object["kind"] == "StatefulSet" {
                        object["status"] = json!({"readyReplicas": 1});
                    }
                    objects.insert(path, object.clone());
                    (200, object)
                }
            };
            let text = reply.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    FakeApi {
        objects,
        requests,
        url,
    }
}

#[test]
fn reconciling_makes_the_host_key_once_and_reports_it() {
    let api = fake_api();
    let kube = Kube::new(&api.url, None, None).unwrap();
    let options = Options {
        namespace: None,
        image: "img".into(),
        resync: Duration::from_secs(30),
    };
    let object = json!({
        "metadata": {"namespace": "dev", "name": "box", "uid": "1234", "generation": 2},
        "spec": {"authorizedKeys": [key_line()]},
    });
    reconcile(&kube, &options, &object).unwrap();
    let objects = api.objects.lock().unwrap().clone();
    let secret = &objects["/api/v1/namespaces/dev/secrets/box-host-key"];
    let text = STANDARD
        .decode(secret["data"]["id_hybrid"].as_str().unwrap())
        .unwrap();
    let identity = Identity::from_file_text(std::str::from_utf8(&text).unwrap()).unwrap();
    let status = &objects["/apis/scriptschnell-term.codefionn.eu/v1alpha1/namespaces/dev/remotemachines/box/status"]
        ["status"];
    assert_eq!(status["fingerprint"], identity.public().fingerprint());
    assert_eq!(status["phase"], "Ready");
    assert_eq!(status["address"], "box.dev.svc:7722");
    assert_eq!(status["url"], "cmdterm://box.dev.svc:7722/home/cmdterm");
    assert_eq!(status["observedGeneration"], 2);
    assert!(objects.contains_key("/api/v1/namespaces/dev/persistentvolumeclaims/box-home"));
    assert!(objects.contains_key("/apis/apps/v1/namespaces/dev/statefulsets/box"));

    // A second pass keeps the key and writes no status, as nothing changed.
    let mut again = object.clone();
    again["status"] = status.clone();
    api.requests.lock().unwrap().clear();
    reconcile(&kube, &options, &again).unwrap();
    let objects = api.objects.lock().unwrap().clone();
    assert_eq!(
        objects["/api/v1/namespaces/dev/secrets/box-host-key"],
        *secret
    );
    let requests = api.requests.lock().unwrap().clone();
    assert!(
        !requests.iter().any(|r| r.starts_with("POST")),
        "{requests:?}"
    );
    assert!(
        !requests.iter().any(|r| r.ends_with("/status")),
        "{requests:?}"
    );
}

#[test]
fn a_wrong_spec_shows_in_the_status() {
    let api = fake_api();
    let kube = Kube::new(&api.url, None, None).unwrap();
    let options = Options {
        namespace: Some("dev".into()),
        image: "img".into(),
        resync: Duration::from_secs(30),
    };
    let object = json!({
        "metadata": {"namespace": "dev", "name": "box", "uid": "1", "generation": 1},
        "spec": {"authorizedKeys": ["nonsense"]},
    });
    assert!(reconcile(&kube, &options, &object).is_err());
    let objects = api.objects.lock().unwrap().clone();
    let status = &objects["/apis/scriptschnell-term.codefionn.eu/v1alpha1/namespaces/dev/remotemachines/box/status"]
        ["status"];
    assert_eq!(status["phase"], "Failed");
    assert!(
        status["message"]
            .as_str()
            .unwrap()
            .starts_with("authorizedKeys[0]")
    );
    // The host key exists anyway, so the fingerprint is there to compare.
    assert!(
        status["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA3-256:")
    );
    assert!(!objects.contains_key("/apis/apps/v1/namespaces/dev/statefulsets/box"));
}
