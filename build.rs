fn main() {
    println!("cargo:rerun-if-changed=desktop/motionwm.rc");
    println!("cargo:rerun-if-changed=assets/brand/icons/motionwm.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile_for("desktop/motionwm.rc", ["motionwm"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the MotionWM application icon");
    }
}
