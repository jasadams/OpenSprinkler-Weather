FROM node

EXPOSE 3101

RUN groupadd osweather && useradd --no-log-init -m -g osweather osweather
USER osweather

ADD --chown=osweather:osweather . weather

WORKDIR weather
RUN npm install
RUN npm run compile
CMD npm start

