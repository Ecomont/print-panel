# Print Panel

**El estado de tus impresoras 3D en la barra de Ubuntu.** Consulta el avance, el tiempo restante y los avisos de impresión. Desde el menú puedes ver las capas, las temperaturas y la cámara, según los datos disponibles.

[Descargar para Ubuntu](https://github.com/Ecomont/print-panel/releases/latest) · [English](../README.md) · [Galería de modelos](models.md) · [Cómo contribuir](../CONTRIBUTING.md)

![Indicador de Print Panel con ejemplos de progreso, impresión terminada y falta de filamento](images/top-bar.png)

## Instalar y añadir una impresora

1. Descarga el `.deb` de [GitHub Releases](https://github.com/Ecomont/print-panel/releases/latest). En Ubuntu 26.04 x86-64, abre una terminal en la carpeta de descargas y ejecuta `sudo apt install ./print-panel_0.3.1_amd64.deb`. También puedes [compilar el paquete](../CONTRIBUTING.md#run-locally).
2. Abre **Print Panel** desde las aplicaciones. El paquete también lo inicia al entrar en tu sesión. El escritorio necesita una bandeja compatible con AppIndicator o StatusNotifierItem.
3. Pulsa **Añadir impresora…** en el indicador. Selecciona la conexión y el modelo e introduce la dirección local y la credencial correspondiente. Pulsa **Probar conexión** y después **Guardar**. Si OrcaSlicer ya tiene guardada tu Bambu por LAN, puedes usar **Importar desde OrcaSlicer…**.

Puedes ejecutar `print-panel --demo` para probar distintos estados con datos de ejemplo.

Abre **Aspecto de la barra…** para previsualizar y cambiar el indicador. Puedes mostrar el porcentaje dentro del anillo, ponerlo en texto u ocultarlo. Desde ahí también puedes mostrar u ocultar el dibujo, el nombre, el tiempo restante y el texto del estado.

Abre **Vista de impresoras…** para ver primero las que necesitan atención. La pestaña **Actividad** guarda avisos de impresión y cambios de conexión. Si una Bambu anuncia una IP nueva en la LAN, Print Panel comprueba su número de serie en el certificado antes de intentar recuperar la conexión.

Cuando una impresión se detiene, la barra muestra el motivo o el código y el tiempo desde que Print Panel detectó la parada. La vista de impresoras ordena las esperas de mayor a menor.

![Vista de impresoras con una incidencia de filamento y dos impresiones en marcha, con datos de demostración](images/printer-overview.png)

## Compatibilidad

| Conector | Datos necesarios | Verificación |
| --- | --- | --- |
| Bambu Lab por LAN | IP, número de serie y código de acceso LAN | Bambu A1 física |
| Klipper con Moonraker | URL local y clave API si se requiere | Servicio simulado |
| OctoPrint | URL local y clave API si se requiere | Servicio y eventos simulados |
| PrusaLink | URL local y clave API o credenciales Digest | Servicio simulado |

La opción **Ver cámara…** usa la cámara LAN integrada de la Bambu A1, A1 mini, P1P o P1S cuando está disponible. Para otros equipos, puedes indicar una URL local JPEG o MJPEG en **Editar impresora**. Print Panel abre la conexión de cámara al mostrar su ventana.

El conector determina la compatibilidad con tu impresora. El modelo determina qué dibujo se muestra. El [catálogo](models.md) recoge los **39 perfiles de modelo** y explica cómo exportar los SVG. Los avisos pendientes quedan en el menú y puedes confirmarlos con **Marcar como visto**.

Los datos de estado y la cámara se consultan por la red local. Las credenciales se guardan en el llavero del escritorio. El código y los dibujos originales se distribuyen con la [licencia MIT](../LICENSE).
