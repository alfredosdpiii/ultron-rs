//! The sandbox refusal note on the model's `bash` results under every working sandbox backend.

use crate::backends_support;
use crate::common::{TempDir, json_obj, runtime_path};
use host::{AllowAll, Host};
use kernel::{Kernel, KernelOptions, Status};
use sandbox::launcher::Mechanism;
use std::path::Path;
use std::sync::Arc;
use ultron_json::JsonValue;

fn run_ok(kernel: &Kernel, code: &str) -> String {
    let result = kernel
        .execute(code, None, None)
        .unwrap_or_else(|error| panic!("{code}: {error}"));
    assert_eq!(result.status, Status::Ok, "{code}: {result:?}");
    result.result.unwrap_or_default()
}

fn bash(kernel: &Kernel, command: &str) -> String {
    let code = format!("print(await bash({command:?}))");
    let result = kernel
        .execute(&code, None, None)
        .unwrap_or_else(|error| panic!("{code}: {error}"));
    assert_eq!(result.status, Status::Ok, "{code}: {result:?}");
    result.stdout
}

#[test]
fn sandbox_refusal_note_backends() {
    let tmp_root = option_env!("CARGO_TARGET_TMPDIR")
        .map(Path::new)
        .unwrap_or_else(|| Path::new("/tmp"));

    for mechanism in backends_support::machine_backends()
        .into_iter()
        .filter_map(Mechanism::parse)
    {
        let name = mechanism.name();
        let dir = TempDir::in_dir(tmp_root, "host-refusal");
        let base = dir.path().canonicalize().unwrap();
        let (home, project) = (base.join("home"), base.join("home/project"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_test"), "SECRET-KEY\n").unwrap();
        std::fs::write(home.join("notes.txt"), "original\n").unwrap();

        let settings = json_obj([(
            "sandbox",
            json_obj([
                ("mode", JsonValue::from("required")),
                ("network", JsonValue::from(false)),
                (
                    "image",
                    backends_support::docker_image()
                        .ok()
                        .map_or(JsonValue::Null, JsonValue::from),
                ),
            ]),
        )]);
        let host = Host::new(&project, project.join(".jobs"), &project, Box::new(AllowAll))
            .sandboxed_with_mechanism(&settings, &home, None, Some(mechanism));
        assert_eq!(host.launcher().unwrap().mechanism(), Some(mechanism));
        let session_tmp = host.launcher().unwrap().policy.tmp.display().to_string();
        let kernel =
            Kernel::new(KernelOptions::new(&project, runtime_path()), Arc::new(host)).unwrap();
        let (home_text, project_text) = (home.display().to_string(), project.display().to_string());
        let read_only = |path: &str| {
            format!(
                concat!(
                    "[sandbox: writing {path} was blocked: writes outside the project ",
                    "are blocked by the sandbox. Writable: {proj}, {proj}/.jobs, ",
                    "{tmp}, /tmp; the sandbox.writable setting adds paths]\n[exit code 1]\n"
                ),
                path = path,
                proj = project_text,
                tmp = session_tmp,
            )
        };

        let redirect = bash(&kernel, &format!("echo x > {home_text}/notes.txt"));
        assert!(redirect.contains("Read-only file system"), "{name}: {redirect}");
        assert!(
            redirect.ends_with(&read_only(&format!("{home_text}/notes.txt"))),
            "{name}: {redirect}"
        );
        let touch = bash(&kernel, &format!("touch {home_text}/new.txt"));
        assert!(
            touch.ends_with(&read_only(&format!("{home_text}/new.txt"))),
            "{name}: {touch}"
        );

        let hidden = bash(&kernel, &format!("cat {home_text}/.ssh/id_test"));
        assert!(!hidden.contains("SECRET"), "{name}: {hidden}");
        let expected_hidden = format!(
            concat!(
                "[sandbox: {home}/.ssh/id_test is hidden by the sandbox ",
                "(credentials and sandbox.hidden paths are invisible to commands); ",
                "it cannot be read or written from here]\n[exit code 1]\n"
            ),
            home = home_text,
        );
        assert!(hidden.ends_with(&expected_hidden), "{name}: {hidden}");

        let network = bash(&kernel, "exec 3<>/dev/tcp/192.0.2.1/80");
        let expected_net = concat!(
            "[sandbox: commands have no network access (sandbox.network is off); ",
            "retrying will not help]\n[exit code 1]\n"
        );
        assert!(network.ends_with(expected_net), "{name}: {network}");

        for command in [
            "echo x > /usr/ultron-refusal-test".to_string(),
            format!("ls {home_text}/missing"),
            format!("echo x > {home_text}/notes.txt; true"),
        ] {
            let text = bash(&kernel, &command);
            assert!(!text.contains("[sandbox:"), "{name}: {command}: {text}");
        }

        let ok_code = format!(
            "r = await bash('''echo x > {home_text}/notes.txt; true''')\n(r.exit_code, r.sandbox_note)"
        );
        let succeeded = run_ok(&kernel, &ok_code);
        assert_eq!(succeeded, "(0, None)", "{name}");

        let job_code = format!(
            concat!(
                "j = await bash('''echo x > {home}/notes.txt''', yield_after=120)\n",
                "await j.result()\n",
                "(j.exit_code, str(j).count('[sandbox: writing {home}/notes.txt was blocked'), ",
                "str(j).splitlines()[-1].startswith('[job '))"
            ),
            home = home_text,
        );
        let job = run_ok(&kernel, &job_code);
        assert_eq!(job, "(1, 1, True)", "{name}");
        kernel.shutdown();
        assert_eq!(
            std::fs::read_to_string(home.join("notes.txt")).unwrap(),
            "original\n"
        );
    }
}
