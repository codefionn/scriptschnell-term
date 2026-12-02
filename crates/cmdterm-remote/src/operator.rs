//! The Kubernetes operator, `scriptschnell-term-remote operator`.
//!
//! It watches `RemoteMachine` resources (`packaging/kubernetes/crd.yaml`)
//! and keeps, for each, a server like `scriptschnell-term-remote serve` running
//! in the cluster: a StatefulSet of one pod, a volume for its home
//! directory, a Service for its port, a ConfigMap with `authorized_keys` and
//! `server.json`, and a Secret with its host key. The operator makes the
//! host key, so the machine's status shows the fingerprint clients compare
//! before they trust it, and the key outlives the pod.
//!
//! Every object but the volume carries an owner reference to its machine, so
//! deleting the machine deletes them. The volume stays unless
//! `storage.keep` is false, since it holds the machine's files.
//!
//! One thread lists every machine, then watches for changes until the next
//! pass; a pass also picks up pods that became ready and load balancer
//! addresses. Objects are written with server-side apply, so a pass that
//! changes nothing writes nothing.

mod kube;

use std::io;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha3::{Digest, Sha3_256};

pub use kube::{FIELD_MANAGER, Kube, Reply, WatchEnd};

use crate::keys::{self, Identity};
use crate::server::ServerConfig;

/// The API group of `RemoteMachine`.
pub const GROUP: &str = "scriptschnell-term.codefionn.eu";
pub const VERSION: &str = "v1alpha1";
pub const KIND: &str = "RemoteMachine";
const PLURAL: &str = "remotemachines";
/// The home directory in the pods, on the machine's volume.
pub const HOME: &str = "/home/cmdterm";
/// The pods' configuration directory, on the volume too: links, the
/// projects the machine shares, sessions' state.
const CONFIG_DIR: &str = "/home/cmdterm/.scriptschnell-term";
/// Where the pods see the host key, `authorized_keys` and `server.json`.
const SERVER_DIR: &str = "/etc/scriptschnell-term-remote";
/// The user and group of the image's `cmdterm` user.
const USER_ID: i64 = 10000;
/// The pod annotation that changes with `server.json`, which the server
/// reads only at start, so a change restarts the pod. `authorized_keys`
/// is read on every login and changes without a restart.
const CONFIG_ANNOTATION: &str = "scriptschnell-term.codefionn.eu/server-json-sha3";

/// What the operator runs with.
#[derive(Clone, Debug)]
pub struct Options {
    /// Only this namespace's machines, else every namespace's.
    pub namespace: Option<String>,
    /// The image of machines that name none.
    pub image: String,
    /// Time between passes over every machine.
    pub resync: Duration,
}

/// This version's image on ghcr.io.
pub fn default_image() -> String {
    format!(
        "ghcr.io/codefionn/scriptschnell-term-remote:{}",
        env!("CARGO_PKG_VERSION")
    )
}

/// The `spec` of a `RemoteMachine`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MachineSpec {
    /// `authorized_keys` lines, options included.
    pub authorized_keys: Vec<String>,
    /// The server's image; the operator's default when unset.
    pub image: Option<String>,
    pub image_pull_policy: Option<String>,
    /// `server.json` as an object.
    pub server: Map<String, Value>,
    pub storage: StorageSpec,
    pub service: ServiceSpec,
    /// Container resources, as in a pod.
    pub resources: Option<Value>,
    /// More environment variables, as in a pod.
    pub env: Vec<Value>,
    /// Which nodes may run the pod. `nodeSelector`, `tolerations`,
    /// `affinity`, `runtimeClassName` and `priorityClassName` are as in a
    /// pod.
    pub node_selector: Option<Value>,
    pub tolerations: Option<Value>,
    pub affinity: Option<Value>,
    pub runtime_class_name: Option<String>,
    pub priority_class_name: Option<String>,
    /// CPU architectures the pod may run on, as `kubernetes.io/arch` names
    /// them (`amd64`, `arm64`). Added to every term of `affinity`'s
    /// required node affinity.
    pub architectures: Vec<String>,
    /// Stops the pod but keeps everything else.
    pub suspend: bool,
    /// Run the pod in the node's user namespace. By default it gets its own
    /// (`hostUsers: false`) with an unmasked `/proc`, which bubblewrap needs
    /// to sandbox clients' terminals in the pod. Clusters without user
    /// namespaces for pods (Kubernetes before 1.33, or a runtime or kernel
    /// without them) need `true`, and their pods run no sandboxes.
    pub host_users: bool,
}

/// The volume of the home directory.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StorageSpec {
    pub size: String,
    pub storage_class_name: Option<String>,
    /// Keep the volume when the machine is deleted.
    pub keep: bool,
}

impl Default for StorageSpec {
    fn default() -> Self {
        Self {
            size: "10Gi".into(),
            storage_class_name: None,
            keep: true,
        }
    }
}

/// How clients reach the server.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub port: u16,
    pub node_port: Option<u16>,
    pub annotations: Option<Map<String, Value>>,
    pub load_balancer_source_ranges: Option<Vec<String>>,
}

impl Default for ServiceSpec {
    fn default() -> Self {
        Self {
            kind: "ClusterIP".into(),
            port: crate::DEFAULT_PORT,
            node_port: None,
            annotations: None,
            load_balancer_source_ranges: None,
        }
    }
}

/// The identity of one `RemoteMachine`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub namespace: String,
    pub name: String,
    pub uid: String,
    pub generation: i64,
}

impl Machine {
    pub fn of(object: &Value) -> Option<Self> {
        let meta = &object["metadata"];
        Some(Self {
            namespace: meta["namespace"].as_str()?.to_owned(),
            name: meta["name"].as_str()?.to_owned(),
            uid: meta["uid"].as_str()?.to_owned(),
            generation: meta["generation"].as_i64().unwrap_or_default(),
        })
    }

    fn labels(&self) -> Value {
        json!({
            "app.kubernetes.io/name": "scriptschnell-term-remote",
            "app.kubernetes.io/instance": self.name,
            "app.kubernetes.io/managed-by": FIELD_MANAGER,
        })
    }

    fn selector(&self) -> Value {
        json!({
            "app.kubernetes.io/name": "scriptschnell-term-remote",
            "app.kubernetes.io/instance": self.name,
        })
    }

    fn owner(&self) -> Value {
        json!([{
            "apiVersion": format!("{GROUP}/{VERSION}"),
            "kind": KIND,
            "name": self.name,
            "uid": self.uid,
            "controller": true,
            "blockOwnerDeletion": true,
        }])
    }

    fn metadata(&self, name: &str, owned: bool) -> Value {
        let mut meta = json!({
            "name": name,
            "namespace": self.namespace,
            "labels": self.labels(),
        });
        if owned {
            meta["ownerReferences"] = self.owner();
        }
        meta
    }

    fn host_key_name(&self) -> String {
        format!("{}-host-key", self.name)
    }

    fn volume_name(&self) -> String {
        format!("{}-home", self.name)
    }

    fn core(&self, resource: &str, name: &str) -> String {
        format!("/api/v1/namespaces/{}/{resource}/{name}", self.namespace)
    }

    fn status_path(&self) -> String {
        format!(
            "/apis/{GROUP}/{VERSION}/namespaces/{}/{PLURAL}/{}/status",
            self.namespace, self.name
        )
    }
}

/// The objects one machine needs, besides its host key.
#[derive(Debug)]
pub struct Desired {
    pub config_map: Value,
    pub volume: Value,
    pub service: Value,
    pub stateful_set: Value,
}

/// The objects for `machine` with `spec`, or why the spec is wrong.
pub fn desired(
    machine: &Machine,
    spec: &MachineSpec,
    default_image: &str,
) -> Result<Desired, String> {
    for (index, line) in spec.authorized_keys.iter().enumerate() {
        if !keys::valid_authorized_line(line) {
            return Err(format!(
                "authorizedKeys[{index}] is not an authorized_keys line: \
                 [options] cmdterm-hybrid-v1 <base64> [comment]"
            ));
        }
    }
    let server = Value::Object(spec.server.clone());
    serde_json::from_value::<ServerConfig>(server.clone())
        .map_err(|error| format!("server: {error}"))?;
    let mut server_json =
        serde_json::to_string_pretty(&server).map_err(|error| error.to_string())?;
    server_json.push('\n');
    let mut authorized = spec
        .authorized_keys
        .iter()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join("\n");
    authorized.push('\n');
    if !matches!(
        spec.service.kind.as_str(),
        "ClusterIP" | "NodePort" | "LoadBalancer"
    ) {
        return Err(format!(
            "service.type {:?} is not ClusterIP, NodePort or LoadBalancer",
            spec.service.kind
        ));
    }
    if spec.service.port == 0 {
        return Err("service.port is 0".into());
    }

    let config_map = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": machine.metadata(&machine.name, true),
        "data": {
            "authorized_keys": authorized,
            "server.json": server_json,
        },
    });

    let mut volume = json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": machine.metadata(&machine.volume_name(), !spec.storage.keep),
        "spec": {
            "accessModes": ["ReadWriteOnce"],
            "resources": {"requests": {"storage": spec.storage.size}},
        },
    });
    if let Some(class) = &spec.storage.storage_class_name {
        volume["spec"]["storageClassName"] = json!(class);
    }

    let mut port = json!({
        "name": "cmdterm",
        "port": spec.service.port,
        "targetPort": "cmdterm",
        "protocol": "TCP",
    });
    if let (Some(node_port), "NodePort" | "LoadBalancer") =
        (spec.service.node_port, spec.service.kind.as_str())
    {
        port["nodePort"] = json!(node_port);
    }
    let mut service = json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": machine.metadata(&machine.name, true),
        "spec": {
            "type": spec.service.kind,
            "selector": machine.selector(),
            "ports": [port],
        },
    });
    if let Some(annotations) = &spec.service.annotations {
        service["metadata"]["annotations"] = Value::Object(annotations.clone());
    }
    if let Some(ranges) = &spec.service.load_balancer_source_ranges {
        service["spec"]["loadBalancerSourceRanges"] = json!(ranges);
    }

    let mut env = vec![json!({"name": "HOME", "value": HOME})];
    env.extend(spec.env.iter().cloned());
    let image = spec
        .image
        .as_deref()
        .filter(|image| !image.is_empty())
        .unwrap_or(default_image);
    let mut container = json!({
        "name": "server",
        "image": image,
        "securityContext": {"allowPrivilegeEscalation": false},
        "args": ["serve", "--config-dir", CONFIG_DIR, "--server-dir", SERVER_DIR],
        "env": env,
        "ports": [{"name": "cmdterm", "containerPort": crate::DEFAULT_PORT, "protocol": "TCP"}],
        "volumeMounts": [
            {"name": "home", "mountPath": HOME},
            {"name": "server", "mountPath": SERVER_DIR, "readOnly": true},
        ],
    });
    if let Some(policy) = &spec.image_pull_policy {
        container["imagePullPolicy"] = json!(policy);
    }
    if let Some(resources) = &spec.resources {
        container["resources"] = resources.clone();
    }
    let digest = Sha3_256::digest(server_json.as_bytes());
    let config_hash: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let mut pod = json!({
        "securityContext": {
            "runAsNonRoot": true,
            "runAsUser": USER_ID,
            "runAsGroup": USER_ID,
            "fsGroup": USER_ID,
            "fsGroupChangePolicy": "OnRootMismatch",
        },
        "enableServiceLinks": false,
        "containers": [container],
        "volumes": [
            {"name": "home", "persistentVolumeClaim": {"claimName": machine.volume_name()}},
            {"name": "server", "projected": {
                "defaultMode": 0o440,
                "sources": [
                    {"secret": {"name": machine.host_key_name(), "items": [
                        {"key": "id_hybrid", "path": "id_hybrid"},
                        {"key": "vault.key", "path": "vault.key"},
                    ]}},
                    {"configMap": {"name": machine.name, "items": [
                        {"key": "authorized_keys", "path": "authorized_keys"},
                        {"key": "server.json", "path": "server.json"},
                    ]}},
                ],
            }},
        ],
    });
    if !spec.host_users {
        pod["hostUsers"] = json!(false);
        pod["containers"][0]["securityContext"]["procMount"] = json!("Unmasked");
    }
    if let Some(selector) = &spec.node_selector {
        pod["nodeSelector"] = selector.clone();
    }
    if let Some(tolerations) = &spec.tolerations {
        pod["tolerations"] = tolerations.clone();
    }
    if let Some(affinity) = node_affinity(spec.affinity.as_ref(), &spec.architectures)? {
        pod["affinity"] = affinity;
    }
    if let Some(class) = &spec.runtime_class_name {
        pod["runtimeClassName"] = json!(class);
    }
    if let Some(class) = &spec.priority_class_name {
        pod["priorityClassName"] = json!(class);
    }
    let stateful_set = json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": machine.metadata(&machine.name, true),
        "spec": {
            "replicas": if spec.suspend { 0 } else { 1 },
            "serviceName": machine.name,
            "selector": {"matchLabels": machine.selector()},
            "template": {
                "metadata": {
                    "labels": machine.labels(),
                    "annotations": {CONFIG_ANNOTATION: config_hash},
                },
                "spec": pod,
            },
        },
    });
    Ok(Desired {
        config_map,
        volume,
        service,
        stateful_set,
    })
}

/// `affinity` with `architectures` added to every required node selector
/// term, which Kubernetes ORs, so each must carry it. `None` without
/// either.
fn node_affinity(
    affinity: Option<&Value>,
    architectures: &[String],
) -> Result<Option<Value>, String> {
    let mut affinity = match affinity {
        None if architectures.is_empty() => return Ok(None),
        None => json!({}),
        Some(affinity) if !affinity.is_object() => return Err("affinity is not an object".into()),
        Some(affinity) => affinity.clone(),
    };
    if architectures.is_empty() {
        return Ok(Some(affinity));
    }
    let arch = json!({
        "key": "kubernetes.io/arch",
        "operator": "In",
        "values": architectures,
    });
    let required = &mut affinity["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"];
    if !required["nodeSelectorTerms"].is_array()
        || required["nodeSelectorTerms"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        required["nodeSelectorTerms"] = json!([{}]);
    }
    for term in required["nodeSelectorTerms"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        if !term.is_object() {
            return Err("affinity: a node selector term is not an object".into());
        }
        match term["matchExpressions"].as_array_mut() {
            Some(expressions) => expressions.push(arch.clone()),
            None => term["matchExpressions"] = json!([arch.clone()]),
        }
    }
    Ok(Some(affinity))
}

/// Where clients reach the machine, from its Service as stored: the load
/// balancer's address, else the Service's name in the cluster. `None`
/// while a load balancer has no address yet.
pub fn address(machine: &Machine, service: &Value) -> Option<String> {
    let spec = &service["spec"];
    let port = spec["ports"][0]["port"]
        .as_u64()
        .unwrap_or(u64::from(crate::DEFAULT_PORT));
    match spec["type"].as_str() {
        Some("LoadBalancer") => {
            let ingress = &service["status"]["loadBalancer"]["ingress"][0];
            let host = ingress["hostname"].as_str().or(ingress["ip"].as_str())?;
            if host.contains(':') {
                Some(format!("[{host}]:{port}"))
            } else {
                Some(format!("{host}:{port}"))
            }
        }
        _ => Some(format!("{}.{}.svc:{port}", machine.name, machine.namespace)),
    }
}

/// The machine's status: its host key, where clients reach it and whether
/// its pod runs.
fn status(
    machine: &Machine,
    identity: Option<&Identity>,
    outcome: Result<(&Value, &Value), &str>,
    suspended: bool,
) -> Value {
    let mut status = json!({
        "observedGeneration": machine.generation,
        "fingerprint": identity.map(|id| id.public().fingerprint()),
        "publicKey": identity.map(|id| id.public().to_line(&format!("{}/{}", machine.namespace, machine.name))),
        "address": Value::Null,
        "nodePort": Value::Null,
        "url": Value::Null,
        "message": Value::Null,
    });
    match outcome {
        Err(message) => {
            status["phase"] = json!("Failed");
            status["message"] = json!(message);
        }
        Ok((service, stateful_set)) => {
            let address = address(machine, service);
            status["url"] = json!(
                address
                    .as_ref()
                    .map(|address| format!("cmdterm://{address}{HOME}"))
            );
            status["address"] = json!(address);
            if service["spec"]["type"] != "ClusterIP" {
                status["nodePort"] = service["spec"]["ports"][0]["nodePort"].clone();
            }
            let ready = stateful_set["status"]["readyReplicas"]
                .as_i64()
                .unwrap_or(0)
                > 0;
            status["phase"] = json!(if suspended {
                "Suspended"
            } else if ready {
                "Ready"
            } else {
                "Pending"
            });
        }
    }
    status
}

/// A new key for a server's vault, as `vault.key` holds it.
fn new_vault_key() -> io::Result<zeroize::Zeroizing<String>> {
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut key[..]).map_err(io::Error::other)?;
    let mut text = zeroize::Zeroizing::new(String::with_capacity(65));
    for byte in key.iter() {
        text.push_str(&format!("{byte:02x}"));
    }
    text.push('\n');
    Ok(text)
}

/// The machine's host key from its Secret, made and stored first when the
/// Secret does not exist, with the key of its vault (`crate::vault`).
fn host_key(kube: &Kube, machine: &Machine) -> io::Result<Identity> {
    let path = machine.core("secrets", &machine.host_key_name());
    let read = |reply: &Reply| -> io::Result<Identity> {
        let data = reply.body["data"]["id_hybrid"].as_str().ok_or_else(|| {
            io::Error::other(format!(
                "Secret {} has no id_hybrid",
                machine.host_key_name()
            ))
        })?;
        let text = STANDARD
            .decode(data)
            .map_err(|_| io::Error::other("id_hybrid is not base64"))?;
        let text = zeroize::Zeroizing::new(
            String::from_utf8(text).map_err(|_| io::Error::other("id_hybrid is not text"))?,
        );
        Identity::from_file_text(&text)
    };
    let reply = kube.get(&path)?;
    if reply.ok() {
        // Secrets made before the vault get its key, once.
        if reply.body["data"]["vault.key"].as_str().is_none() {
            let patch =
                json!({"data": {"vault.key": STANDARD.encode(new_vault_key()?.as_bytes())}});
            let patched = kube.merge_patch(&path, &patch)?;
            if !patched.ok() {
                return Err(patched.error("store the vault key"));
            }
        }
        return read(&reply);
    }
    if reply.status != 404 {
        return Err(reply.error("read the host key"));
    }
    let identity = Identity::generate()?;
    let secret = json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "type": "Opaque",
        "metadata": machine.metadata(&machine.host_key_name(), true),
        "data": {
            "id_hybrid": STANDARD.encode(identity.to_file_text().as_bytes()),
            "vault.key": STANDARD.encode(new_vault_key()?.as_bytes()),
        },
    });
    let created = kube.create(
        &format!("/api/v1/namespaces/{}/secrets", machine.namespace),
        &secret,
    )?;
    match created.status {
        200..300 => Ok(identity),
        // Made meanwhile by another pass: that one counts.
        409 => read(&kube.get(&path)?),
        _ => Err(created.error("store the host key")),
    }
}

/// Brings the objects of the machine `object` in line with its spec and
/// writes its status.
pub fn reconcile(kube: &Kube, options: &Options, object: &Value) -> io::Result<()> {
    let Some(machine) = Machine::of(object) else {
        return Err(io::Error::other(
            "a RemoteMachine without name, namespace or uid",
        ));
    };
    if !object["metadata"]["deletionTimestamp"].is_null() {
        return Ok(());
    }
    let spec = serde_json::from_value::<MachineSpec>(object["spec"].clone());
    let identity = host_key(kube, &machine);
    let result = match (&spec, &identity) {
        (Err(error), _) => Err(format!("spec: {error}")),
        (_, Err(error)) => Err(error.to_string()),
        (Ok(spec), Ok(_)) => match desired(&machine, spec, &options.image) {
            Err(message) => Err(message),
            Ok(desired) => apply(kube, &machine, &desired).map_err(|error| error.to_string()),
        },
    };
    let suspended = spec.as_ref().is_ok_and(|spec| spec.suspend);
    let status = match &result {
        Ok((service, stateful_set)) => status(
            &machine,
            identity.as_ref().ok(),
            Ok((service, stateful_set)),
            suspended,
        ),
        Err(message) => status(&machine, identity.as_ref().ok(), Err(message), suspended),
    };
    if object["status"] != status {
        let reply = kube.merge_patch(&machine.status_path(), &json!({"status": status}))?;
        if !reply.ok() {
            return Err(reply.error("write the status"));
        }
    }
    result.map(|_| ()).map_err(io::Error::other)
}

/// Writes `desired` and returns the Service and the StatefulSet as stored.
fn apply(kube: &Kube, machine: &Machine, desired: &Desired) -> io::Result<(Value, Value)> {
    kube.apply(
        &machine.core("configmaps", &machine.name),
        &desired.config_map,
    )?;
    // Created once: a volume's size and class mostly cannot change.
    let volume = machine.core("persistentvolumeclaims", &machine.volume_name());
    let reply = kube.get(&volume)?;
    if reply.status == 404 {
        let created = kube.create(
            &format!(
                "/api/v1/namespaces/{}/persistentvolumeclaims",
                machine.namespace
            ),
            &desired.volume,
        )?;
        if !created.ok() && created.status != 409 {
            return Err(created.error("create the volume"));
        }
    } else if !reply.ok() {
        return Err(reply.error("read the volume"));
    }
    let service = kube.apply(&machine.core("services", &machine.name), &desired.service)?;
    let stateful_set = kube.apply(
        &format!(
            "/apis/apps/v1/namespaces/{}/statefulsets/{}",
            machine.namespace, machine.name
        ),
        &desired.stateful_set,
    )?;
    Ok((service, stateful_set))
}

fn machines_path(namespace: Option<&str>) -> String {
    match namespace {
        Some(namespace) => format!("/apis/{GROUP}/{VERSION}/namespaces/{namespace}/{PLURAL}"),
        None => format!("/apis/{GROUP}/{VERSION}/{PLURAL}"),
    }
}

fn log_outcome(object: &Value, outcome: io::Result<()>) {
    if let Err(error) = outcome {
        let meta = &object["metadata"];
        eprintln!(
            "scriptschnell-term-remote operator: {}/{}: {error}",
            meta["namespace"].as_str().unwrap_or("?"),
            meta["name"].as_str().unwrap_or("?"),
        );
    }
}

/// Runs the operator until the process ends. Errors of single machines go
/// to their status and the log; a failing API server is retried.
pub fn run(kube: &Kube, options: &Options) -> io::Result<()> {
    let path = machines_path(options.namespace.as_deref());
    eprintln!(
        "scriptschnell-term-remote operator: watching {KIND} in {}, default image {}",
        options.namespace.as_deref().unwrap_or("every namespace"),
        options.image
    );
    loop {
        let list = match kube.get(&path) {
            Ok(reply) if reply.ok() => reply.body,
            Ok(reply) => {
                eprintln!(
                    "scriptschnell-term-remote operator: {} (is packaging/kubernetes/crd.yaml applied?)",
                    reply.error("list the machines")
                );
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
            Err(error) => {
                eprintln!("scriptschnell-term-remote operator: list the machines: {error}");
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
        };
        for object in list["items"].as_array().into_iter().flatten() {
            log_outcome(object, reconcile(kube, options, object));
        }
        let mut version = list["metadata"]["resourceVersion"]
            .as_str()
            .unwrap_or("0")
            .to_owned();
        let pass = Instant::now() + options.resync;
        while let Some(left) = pass
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        {
            let end = kube.watch(&path, &version, left, |kind, object| {
                if matches!(kind, "ADDED" | "MODIFIED") {
                    log_outcome(object, reconcile(kube, options, object));
                }
            });
            match end {
                Ok(WatchEnd::Done(seen)) => version = seen,
                Ok(WatchEnd::Expired) => break,
                Err(error) => {
                    eprintln!("scriptschnell-term-remote operator: watch: {error}");
                    std::thread::sleep(Duration::from_secs(5));
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
