# Security policy

[Español](#política-de-seguridad)

## Reporting a vulnerability

Please **don't open a public issue**. Use GitHub's private reporting instead: the **Security** tab of
this repository, then **Report a vulnerability**. Only the maintainers will see it.

It helps to include the version or commit, your distribution, the steps to reproduce it and, if a file
triggers it, how to create one like it.

This is a volunteer project, with no guaranteed response times and no bounties. Fixes go to the latest
version only.

## What counts

Ventanal treats these as hostile: files you receive, archives, file names, USB drives and other disks.
Especially interesting:

- A file that does something just by being shown in a folder or previewed.
- An archive that writes outside its destination, or fills the disk without asking.
- Escaping the `bwrap` sandbox, or reading other files from inside it.
- Copying, moving, restoring or deleting something other than what was chosen.
- A name that disguises what a file is.

Not covered: programs already running as your user, which can do whatever Ventanal can, and
vulnerabilities in GTK, 7-Zip, Poppler and the like, unless Ventanal makes them worse. Report those to
their projects.

## Known limits

- Extraction checks that the parts of a split archive are regular files before opening them. Another
  program with write access to that folder could swap one in between.
- Some dialogs still show deceptive names as they are.

---

# Política de seguridad

## Avisar de un fallo

Por favor, **no abras una incidencia pública**. Usa los avisos privados de GitHub: pestaña **Security**
de este repositorio y **Report a vulnerability**. Solo lo verán quienes mantienen el proyecto.

Ayuda que incluyas la versión o el commit, tu distribución, los pasos para reproducirlo y, si lo
provoca un archivo, cómo crear uno parecido.

Es un proyecto hecho por voluntarios, sin plazos de respuesta garantizados ni recompensas. Solo se
corrige la última versión.

## Qué cuenta

Ventanal trata como hostiles los archivos que recibes, los comprimidos, los nombres, los USB y otros
discos. Interesa sobre todo:

- Un archivo que haga algo solo por verse en una carpeta o en la vista previa.
- Un comprimido que escriba fuera de su destino, o que llene el disco sin preguntar.
- Salir del encierro de `bwrap`, o leer otros archivos desde dentro.
- Copiar, mover, restaurar o borrar algo distinto de lo elegido.
- Un nombre que disimule lo que es un archivo.

No entran los programas que ya se ejecutan con tu usuario, que pueden hacer lo mismo que Ventanal, ni
los fallos de GTK, 7-Zip, Poppler y similares, salvo que Ventanal los agrave. Avisa de esos en sus
proyectos.

## Límites conocidos

- Al extraer se comprueba que las partes de un archivo dividido sean archivos normales antes de
  abrirlas. Otro programa con permiso de escritura en esa carpeta podría cambiar una justo en medio.
- Algunos diálogos todavía muestran tal cual los nombres engañosos.
