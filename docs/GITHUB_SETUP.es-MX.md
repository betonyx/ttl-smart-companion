# Cómo crear el repositorio en GitHub y generar los instaladores (Windows, macOS ARM y Linux)

## Paso 1: Crear el repositorio en GitHub
1. Entra a <https://github.com/new> con tu cuenta.
2. En **Repository name**, escribe: `ttl-smart-companion` (o `ttl-smart-companion-github`).
3. Elige **Public** (para usar GitHub Actions gratis).
4. **No** marques "Add a README" ni "Add .gitignore" (ya están creados en tu carpeta).
5. Haz clic en **Create repository** y copia la URL HTTPS (ej. `https://github.com/TU_USUARIO/ttl-smart-companion.git`).

---

## Paso 2: Subir la carpeta `ttl-smart-companion-github`
Abre PowerShell dentro de la carpeta `ttl-smart-companion-github` y ejecuta:

```powershell
git init
git add .
git commit -m "Initial release v0.2.0"
git branch -M main
git remote add origin https://github.com/TU_USUARIO/ttl-smart-companion.git
git push -u origin main
```

---

## Paso 3: Generar automáticamente los instaladores para Windows, macOS ARM y Linux
Cuando quieras publicar una versión en **Releases**, crea un tag que empiece con `v` y súbelo:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

1. Ve a tu repo en GitHub → pestaña **Actions** → verás corriendo el workflow **Release TTL Smart Companion**.
2. Al terminar (~10–15 min), ve a **Releases** en tu repositorio.
3. Ahí aparecerá un borrador (**Draft**) con los instaladores listos:
   - **Windows:** `.msi` y `-setup.exe`
   - **macOS ARM (Apple Silicon):** `.dmg`
   - **Linux:** `.AppImage` y `.deb`
4. Haz clic en **Edit** → **Publish release**.
