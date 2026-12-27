//! Image de l'aperçu restée sur la carte, à ouvrir avec Direct3D 11 puis « WGL_NV_DX_interop2 ».

/// Texture BGRA partagée.
#[derive(Debug)]
pub struct Shared {
    /// Pour `ID3D11Device::OpenSharedResource`. Ne pas la fermer. La même texture revient avec la même poignée.
    pub handle: isize,
    /// Carte graphique où elle se trouve : parties basse et haute de son LUID.
    pub luid: (u32, i32),
    /// Tant que cette copie existe, la capture n'écrit plus dans la texture.
    pub(super) _keep: std::sync::Arc<()>,
}
