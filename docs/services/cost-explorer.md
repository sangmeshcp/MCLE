# Cost Explorer

Cost category definitions, anomaly monitors and anomaly subscriptions, with tags, are kept and
validated. MCLE meters no usage and has no prices, so cost, usage, forecast and dimension
reports answer `DataUnavailableException` instead of inventing figures, and `GetAnomalies`
finds none. No alert is ever sent.
