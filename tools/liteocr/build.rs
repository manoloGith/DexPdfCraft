//! Compila la interfaz (`ui/app.slint`) con el estilo Cupertino claro (aspecto macOS).

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("cupertino-light".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("interfaz Slint");
}
