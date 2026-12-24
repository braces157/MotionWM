use std::path::Path;
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=desktop/motionwm.rc");
    println!("cargo:rerun-if-changed=assets/brand/icons/motionwm.ico");
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let resource = Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("motionwm.rc");
        let template = fs::read_to_string("desktop/motionwm.rc").expect("read the resource file");
        let part = |name: &str| env::var(format!("CARGO_PKG_VERSION_{name}")).expect("version");
        let (major, minor, patch) = (part("MAJOR"), part("MINOR"), part("PATCH"));
        let numbers = format!("{major},{minor},{patch},0");
        fs::write(
            &resource,
            template
                .replace("@NUMBERS@", &numbers)
                .replace("@VERSION@", &format!("{major}.{minor}.{patch}")),
        )
        .expect("write the resource file");
        embed_resource::compile_for(resource, ["motionwm"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the MotionWM icon and version");
    }
}
