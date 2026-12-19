# BMW diagnostics on this ARM64 laptop

Run `./check_ediabas.sh` from this project to replay the offline checks. The script uses Ubuntu Mono 6.14.1 locally under .private/ediabas and the [EdiabasLib binary release](https://github.com/uholeschak/ediabaslib/releases/tag/binaries_20260607). The archive matched the release SHA-256. The .NET command-line program runs under Linux without Windows or Wine. No system-wide installation was made.

The checks cover BASE1 job enumeration and table lookup, then simulated IDENT using the upstream D60M47A0_DCAN sample and recorded BMW FAST responses. The output under .private/ediabas/sim.log describes the simulated ECU only. This is a different protocol and model from your E46. There was no USB communication, physical ECU programming, or testing of recovery.

## Reference material
- [BMW AOS platform requirements](https://aos.bmwgroup.com/technical-requirements)
- [BMW Group application overview](https://bmwtechinfo.bmwgroup.com/tisUI/assets/site_information.pdf)
- [BMW CarData API](https://bmw-cardata.bmwgroup.com/customer/public/api-specification) for telematics
- [EdiabasLib command line](https://github.com/uholeschak/ediabaslib/blob/master/docs/EdiabasTest_parameters.md)
- [MS430DS0 job reference](https://github.com/emdzej/ediabasx-docs-sgbd/blob/main/docs/sgbd/MS430DS0.md) for MS43 diagnostics

## Open items

The generic EdiabasLib test does not install BMW ISTA/P, BMW programming data or the licensed MS430DS0.prg diagnostic file. The latter was not located locally. Keep the existing MS43 reader separate. There is no verified programming API connection.

## Suggested BMW support enquiry

Does my workshop entitlement provide a documented API for E46 MS43 programming via ICOM on Linux ARM64? If so, please provide the SDK download, supported operating systems and transports, programming data requirements, and validation and interrupted-programming recovery documentation. If this is only supported with ISTA/P, is a documented integration available for a Linux front end?
